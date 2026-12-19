// End-to-end check of the live site with the test login account.
// Run by .github/workflows/e2e.yml (Actions > E2E > Run workflow), or locally:
//   cd e2e && npm install --no-package-lock && npx playwright install chromium
//   TEST_LOGIN_TOKEN=... node live.mjs
// Against a local server: put https-proxy.mjs in front of it and set
// E2E_BASE_URL=https://localhost:8443 E2E_IGNORE_HTTPS_ERRORS=1.
// Spends no credits and calls no AI: it only signs in, edits one draft field,
// downloads its PDF, opens pages, deletes the draft it used and signs out.
// Screenshots and summary.json/summary.md go to e2e/artifacts (or E2E_OUT).
import { chromium } from "playwright";
import { mkdir, writeFile, appendFile } from "node:fs/promises";
import path from "node:path";

const BASE = (process.env.E2E_BASE_URL || "https://cvcrft.com").replace(/\/$/, "");
const TOKEN = process.env.TEST_LOGIN_TOKEN || "";
const OUT = process.env.E2E_OUT || path.join(path.dirname(new URL(import.meta.url).pathname), "artifacts");
const RUN = `E2E ${new Date().toISOString().replace(/[-:T]/g, "").slice(0, 14)}`;
const NAME_INPUT = 'input[placeholder="e.g., John Smith"], input[placeholder="مثال: أحمد محمد"]';

const results = [];
let page;
let shot = 0;

async function step(name, fn) {
  const started = Date.now();
  let status = "pass";
  let detail = "";
  try {
    detail = (await fn()) || "";
  } catch (error) {
    status = "fail";
    detail = String(error?.message || error).split("\n")[0].slice(0, 300);
  }
  let screenshot = "";
  if (page && !page.isClosed()) {
    screenshot = `${String(++shot).padStart(2, "0")}-${name.replace(/[^a-z0-9]+/gi, "-").replace(/^-|-$/g, "").toLowerCase()}.png`;
    await page.screenshot({ path: path.join(OUT, screenshot), fullPage: true }).catch(() => (screenshot = ""));
  }
  results.push({ step: name, status, ms: Date.now() - started, detail, screenshot });
  console.log(`${status === "pass" ? "PASS" : "FAIL"}  ${name}${detail ? ` (${detail})` : ""}`);
  return status === "pass";
}

function expect(condition, message) {
  if (!condition) throw new Error(message);
}

// Opens a page and checks it answered 200 and was not sent elsewhere (e.g. to /login).
async function open(urlPath, expectedPath = urlPath.split("?")[0]) {
  const response = await page.goto(`${BASE}${urlPath}`, { waitUntil: "domcontentloaded" });
  expect(response, `no response for ${urlPath}`);
  expect(response.status() === 200, `${urlPath} answered ${response.status()}`);
  const landed = new URL(page.url()).pathname;
  expect(landed === expectedPath, `${urlPath} ended at ${landed}`);
  return `200 ${landed}`;
}

// A same-origin request from the page, with its CSRF token, as the app's own JS sends it.
async function pageFetch(urlPath, method) {
  return page.evaluate(
    async ({ urlPath, method }) => {
      const token = document.querySelector('meta[name="csrf-token"]')?.content || "";
      const response = await fetch(urlPath, {
        method,
        headers: { "X-CSRF-Token": token, Accept: "application/json" },
        credentials: "same-origin",
        redirect: "manual",
      });
      return response.status;
    },
    { urlPath, method }
  );
}

async function main() {
  await mkdir(OUT, { recursive: true });
  if (TOKEN.length < 32) {
    results.push({ step: "TEST_LOGIN_TOKEN set", status: "fail", ms: 0, detail: "missing or shorter than 32", screenshot: "" });
    return;
  }

  const browser = await chromium.launch({ executablePath: process.env.E2E_CHROMIUM_PATH || undefined });
  const context = await browser.newContext({
    acceptDownloads: true,
    locale: "en-US",
    viewport: { width: 1280, height: 900 },
    // A local run behind e2e/https-proxy.mjs, whose certificate is self-signed.
    ignoreHTTPSErrors: process.env.E2E_IGNORE_HTTPS_ERRORS === "1",
  });
  page = await context.newPage();
  page.setDefaultTimeout(30_000);
  let resumeId = null;
  let deleted = false;
  let signedIn = false;

  try {
    // Signed out.
    for (const [name, urlPath] of [["home (signed out)", "/"], ["privacy", "/privacy"], ["terms", "/terms"], ["login page", "/login"]]) {
      await step(name, () => open(urlPath));
    }

    signedIn = await step("sign in at /test-login", async () => {
      await open("/test-login");
      await page.fill("#token", TOKEN);
      const [response] = await Promise.all([
        page.waitForNavigation({ waitUntil: "domcontentloaded" }),
        page.click('form[action="/test-login"] button[type="submit"]'),
      ]);
      const landed = new URL(page.url()).pathname;
      expect(response && response.status() === 200, `sign-in ended with ${response?.status()}`);
      expect(!landed.startsWith("/test-login") && !landed.startsWith("/login"), `still signed out at ${landed}`);
      return landed;
    });
    if (!signedIn) return;

    await step("builder list (/resumes)", () => open("/resumes"));

    await step("open a CV draft (/resumes/new)", async () => {
      // The first visit may render a new draft at /resumes/new; the next one redirects to its edit page.
      let response = await page.goto(`${BASE}/resumes/new`, { waitUntil: "domcontentloaded" });
      if (new URL(page.url()).pathname === "/resumes/new") {
        response = await page.goto(`${BASE}/resumes/new`, { waitUntil: "domcontentloaded" });
      }
      expect(response?.status() === 200, `answered ${response?.status()}`);
      const match = new URL(page.url()).pathname.match(/^\/resumes\/(\d+)\/edit$/);
      expect(match, `ended at ${new URL(page.url()).pathname}`);
      resumeId = match[1];
      await page.locator(NAME_INPUT).first().waitFor({ state: "visible" });
      return `resume ${resumeId}`;
    });

    if (resumeId) {
      await step("edit the name and autosave", async () => {
        const saved = page.waitForResponse(
          (r) => r.url().includes(`/resumes/${resumeId}/save_draft`) && r.request().method() === "POST",
          { timeout: 20_000 }
        );
        const input = page.locator(NAME_INPUT).first();
        await input.fill(RUN);
        const response = await saved;
        expect(response.ok(), `save_draft answered ${response.status()}`);
        return `save_draft ${response.status()}`;
      });

      await step("reload keeps the edit", async () => {
        await page.reload({ waitUntil: "domcontentloaded" });
        const input = page.locator(NAME_INPUT).first();
        await input.waitFor({ state: "visible" });
        const value = await input.inputValue();
        expect(value === RUN, `name is "${value}"`);
        return value;
      });

      await step("download the PDF", async () => {
        const response = await page.request.get(`${BASE}/resumes/${resumeId}/generate_pdf`);
        expect(response.status() === 200, `answered ${response.status()}`);
        const body = await response.body();
        expect(body.subarray(0, 4).toString("latin1") === "%PDF", "body is not a PDF");
        await writeFile(path.join(OUT, "resume.pdf"), body);
        return `${body.length} bytes`;
      });
    }

    await step("credits page", () => open("/credits"));
    await step("coach page", () => open("/coach"));
    await step("profile page", () => open("/profile"));
  } finally {
    if (resumeId && signedIn) {
      await step("delete the CV draft", async () => {
        await open("/resumes");
        const status = await pageFetch(`/resumes/${resumeId}`, "DELETE");
        expect(status === 204, `DELETE answered ${status}`);
        const after = await page.request.get(`${BASE}/resumes/${resumeId}.json`, { maxRedirects: 0 });
        expect(after.status() === 404, `still there (${after.status()})`);
        deleted = true;
        return `deleted ${resumeId}`;
      });
    }
    if (signedIn) {
      await step("sign out", async () => {
        if (!page.url().startsWith(BASE)) await open("/");
        const status = await pageFetch("/auth/logout", "DELETE");
        expect([0, 302, 303].includes(status), `logout answered ${status}`); // 0: opaque redirect
        const response = await page.goto(`${BASE}/profile`, { waitUntil: "domcontentloaded" });
        const landed = new URL(page.url()).pathname;
        expect(landed !== "/profile", `still signed in (${response?.status()} ${landed})`);
        return `signed out, /profile -> ${landed}`;
      });
    }
    if (resumeId && !deleted) console.log(`Left resume ${resumeId} behind: delete it by hand.`);
    await browser.close();
  }
}

async function report() {
  const failed = results.filter((r) => r.status !== "pass");
  const rows = results.map((r) => `| ${r.status === "pass" ? "PASS" : "FAIL"} | ${r.step} | ${r.ms} ms | ${r.detail.replace(/\|/g, "/")} |`);
  const table = ["| Result | Step | Time | Detail |", "| --- | --- | --- | --- |", ...rows].join("\n");
  const summary = `# Live E2E: ${failed.length ? `${failed.length} failed` : "all passed"}\n\n${BASE}, ${new Date().toISOString()}\n\n${table}\n`;
  await mkdir(OUT, { recursive: true });
  await writeFile(path.join(OUT, "summary.json"), JSON.stringify({ base: BASE, results }, null, 2));
  await writeFile(path.join(OUT, "summary.md"), summary);
  if (process.env.GITHUB_STEP_SUMMARY) await appendFile(process.env.GITHUB_STEP_SUMMARY, summary);
  console.log(`\n${table}\n`);
  console.log(failed.length ? `${failed.length} of ${results.length} steps failed` : `All ${results.length} steps passed`);
  return failed.length === 0 && results.length > 0;
}

let ok = false;
try {
  await main();
} catch (error) {
  results.push({ step: "run", status: "fail", ms: 0, detail: String(error?.message || error).split("\n")[0], screenshot: "" });
} finally {
  ok = await report();
}
process.exit(ok ? 0 : 1);
