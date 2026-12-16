// Pure helpers, no React Native imports: `node --test src/parse.test.ts` runs them as is.

export type Frame = { kind: 'chunk'; text: string } | { kind: 'done'; text: string } | { kind: 'error' };

// <meta name="csrf-token" content="..."> in either attribute order.
export function csrfFromHtml(html: string): string | null {
  for (const tag of html.match(/<meta\b[^>]*>/gi) ?? []) {
    if (!/\bname\s*=\s*["']csrf-token["']/i.test(tag)) continue;
    const m = tag.match(/\bcontent\s*=\s*["']([^"']*)["']/i);
    if (m) return m[1];
  }
  return null;
}

// verify_otp ends on /auth/status when the code was right; a wrong code lands on /login?...
export function signedIn(url: string, json: unknown): boolean {
  const path = url.split(/[?#]/)[0];
  return path.endsWith('/auth/status') && (json as { authenticated?: unknown } | null)?.authenticated === true;
}

// POST /coach/chats redirects to /coach/chats/:id.
export function chatIdFromUrl(url: string): number | null {
  const m = url.split(/[?#]/)[0].match(/\/coach\/chats\/(\d+)\/?$/);
  return m ? Number(m[1]) : null;
}

// The control type of a frame: welcome, ping, confirm_subscription, ...
export function cableType(raw: string): string | null {
  try {
    const type = (JSON.parse(raw) as { type?: unknown } | null)?.type;
    return typeof type === 'string' ? type : null;
  } catch {
    return null;
  }
}

// One Action Cable frame. Chunks carry the whole text so far, not a delta.
export function cableFrame(raw: string): Frame | null {
  let data: { type?: string; message?: { type?: string; text?: unknown } };
  try {
    data = JSON.parse(raw);
  } catch {
    return null;
  }
  if (data.type === 'reject_subscription' || data.type === 'disconnect') return { kind: 'error' };
  const msg = data.message;
  if (data.type || !msg || typeof msg !== 'object') return null;
  const text = typeof msg.text === 'string' ? msg.text : '';
  if (msg.type === 'chunk') return { kind: 'chunk', text };
  if (msg.type === 'done') return { kind: 'done', text };
  if (msg.type === 'error') return { kind: 'error' };
  return null;
}
