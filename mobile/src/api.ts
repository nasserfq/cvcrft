import Constants from 'expo-constants';
import { File, Paths } from 'expo-file-system';
import { lang } from './i18n';
import { chatIdFromUrl, csrfFromHtml, signedIn } from './parse';

// The app shares the website's session cookie: every request sends credentials.
export const base: string = (
  process.env.EXPO_PUBLIC_API_URL ||
  (Constants.expoConfig?.extra?.apiUrl as string | undefined) ||
  'https://cvcrft.com'
).replace(/\/+$/, '');

export class ApiError extends Error {
  constructor(
    public status: number,
    public serverMessage: string | null,
  ) {
    super(serverMessage ?? `HTTP ${status}`);
  }
}

export type Me = { id: number; email: string; credits: number | null; coach: boolean };
export type Resume = { id: number; complete_name: string | null; updated_at: string; pdf_url: string };
export type AnalysisStatus = { status: string; progress: number | null; completed: boolean; failed: boolean; error_message: string | null };
export type Section = { score: number; feedback?: string };
export type Improvement = string | { issue?: string; suggestion?: string; priority?: string };
export type Results = {
  overall_score?: number;
  section_scores?: Record<string, Section>;
  strengths?: string[];
  improvements?: Improvement[];
  ats_tips?: string[];
  detailed_feedback?: Record<string, string>;
  keyword_analysis?: { found_keywords?: string[]; missing_keywords?: string[]; industry_match?: string };
};
export type Analysis = { id: number; status: string; target_job: string | null; results: Results | null };
export type Generation = { status: string; metadata?: { pdf_generated?: boolean } };

type Opts = { method?: string; json?: unknown; form?: Record<string, string> | FormData; accept?: string };

let csrf: string | null = null;

// /login renders signed out and redirects to /profile signed in: both print the token.
export async function refreshCsrf(): Promise<void> {
  const res = await fetch(`${base}/login?return_to=/profile`, { credentials: 'include', headers: { Accept: 'text/html' } });
  csrf = csrfFromHtml(await res.text());
}

const isJson = (res: Response) => (res.headers.get('content-type') ?? '').includes('json');

async function send(path: string, opts: Opts, retried = false): Promise<Response> {
  const method = opts.method ?? 'GET';
  const headers: Record<string, string> = { Accept: opts.accept ?? 'application/json' };
  let body: string | FormData | undefined;
  if (opts.json !== undefined) {
    headers['Content-Type'] = 'application/json';
    body = JSON.stringify(opts.json);
  } else if (opts.form instanceof FormData) {
    body = opts.form;
  } else if (opts.form) {
    headers['Content-Type'] = 'application/x-www-form-urlencoded';
    body = new URLSearchParams(opts.form).toString();
  }
  if (method !== 'GET' && csrf) headers['X-CSRF-Token'] = csrf;
  const res = await fetch(base + path, { method, headers, body, credentials: 'include' });
  // A stale token is an HTML 422; app errors are JSON 422s and are not retried.
  if (res.status === 422 && !retried && !isJson(res)) {
    await refreshCsrf();
    return send(path, opts, true);
  }
  return res;
}

export async function api<T>(path: string, opts: Opts = {}): Promise<T> {
  const res = await send(path, opts);
  const data = isJson(res) ? await res.json().catch(() => null) : null;
  if (!res.ok) throw new ApiError(res.status, typeof data?.error === 'string' ? data.error : null);
  return data as T;
}

// Fetch keeps the cookie, so files are fetched here and written to the cache.
export async function download(path: string, name: string): Promise<string> {
  const res = await fetch(base + path, { credentials: 'include' });
  if (!res.ok) throw new ApiError(res.status, null);
  const file = new File(Paths.cache, name.replace(/[\\/:*?"<>|]/g, '-'));
  await file.write(new Uint8Array(await res.arrayBuffer()));
  return file.uri;
}

// Sign-in

export async function sendCode(email: string): Promise<boolean> {
  await refreshCsrf();
  const res = await send('/auth/send_otp', {
    method: 'POST',
    accept: 'text/html',
    form: { email, privacy_consent: '1', return_to: '/auth/status' },
  });
  return res.url.includes('otp_sent=true');
}

// return_to=/auth/status keeps Rails from opening a draft résumé at /resumes/new.
export async function verifyCode(email: string, code: string): Promise<boolean> {
  const res = await send('/auth/verify_otp', {
    method: 'POST',
    form: { email, otp_code: code, privacy_consent: '1', return_to: '/auth/status' },
  });
  const ok = signedIn(res.url, isJson(res) ? await res.json().catch(() => null) : null);
  if (ok) await refreshCsrf(); // Devise drops the token on sign-in.
  return ok;
}

// null when signed out. A 404 means the server has no /api/me yet.
export async function me(retry = true): Promise<Me | null> {
  try {
    return await api<Me>('/api/me');
  } catch (e) {
    if (!(e instanceof ApiError) || e.status !== 401) throw e;
    if (!retry) return null;
    // A pending flash makes the reader refuse the session once; this request consumes it.
    await fetch(`${base}/auth/status`, { credentials: 'include', headers: { Accept: 'application/json' } });
    return me(false);
  }
}

export async function signOut(): Promise<void> {
  await send('/auth/logout', { method: 'DELETE', accept: 'text/html' });
  await refreshCsrf();
}

export async function deleteAccount(): Promise<void> {
  const res = await send('/profile', { method: 'DELETE', accept: 'text/html' });
  if (!res.ok) throw new ApiError(res.status, null);
  await refreshCsrf();
}

export const exportData = () => download('/profile/export', 'seera-data.json');

// CVs

export const resumes = () => api<Resume[]>('/resumes.json');

// Analysis

export async function analyze(file: { uri: string; name: string }, targetJob: string): Promise<number> {
  const form = new FormData();
  // React Native's FormData takes a file as {uri, name, type}.
  form.append('pdf_file', { uri: file.uri, name: file.name, type: 'application/pdf' } as unknown as Blob);
  form.append('target_job', targetJob);
  form.append('language', lang);
  const res = await api<{ success: boolean; analysis_id?: number; error?: string }>('/cv-analysis.json', { method: 'POST', form });
  if (!res?.success || !res.analysis_id) throw new ApiError(200, res?.error ?? null);
  return res.analysis_id;
}

export const analysisStatus = (id: number) => api<AnalysisStatus>(`/cv-analysis/${id}/status.json`);
export const analysis = (id: number) => api<Analysis>(`/cv-analysis/${id}.json`);

// Job CV

export async function generate(resumeId: number, jobDescription: string): Promise<number> {
  const res = await api<{ cv_generation_id: number }>('/cv_generations', {
    method: 'POST',
    json: { cv_generation: { resume_id: resumeId, job_description: jobDescription } },
  });
  return res.cv_generation_id;
}

export const generation = (id: number) => api<Generation>(`/cv_generations/${id}/status.json`);

// Coach

export async function startChat(): Promise<number> {
  const res = await send('/coach/chats', { method: 'POST', accept: 'text/html', form: { path: 'scratch' } });
  const id = chatIdFromUrl(res.url);
  if (id === null) throw new ApiError(res.status, null);
  return id;
}

export const sendMessage = (chatId: number, content: string) =>
  api<null>(`/coach/chats/${chatId}/message`, { method: 'POST', form: { content } });
