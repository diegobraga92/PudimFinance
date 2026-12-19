/** Runtime server URL, persisted locally and falling back to the build-time default. */

import { logEvent } from './app-log';

const SERVER_URL_KEY = 'pudim_server_url';

let cached: string | null = null;

/** True when the current page itself is served over HTTPS. */
function isHttpsPage(): boolean {
  try {
    return typeof window !== 'undefined' && window.location.protocol === 'https:';
  } catch {
    return false;
  }
}

/**
 * True when `url` would be blocked as mixed content from the current page.
 *
 * Browsers refuse `http://` fetches from an `https://` page, so callers use
 * this to reject such addresses with a clear message (and to ignore stale
 * plain-HTTP values saved before the app moved behind TLS).
 */
export function isMixedContentUrl(url: string): boolean {
  return isHttpsPage() && /^http:\/\//i.test(url);
}

/** Default from the environment, or localhost for dev. */
export function getDefaultServerUrl(): string {
  const env = (import.meta as { env?: { VITE_API_BASE_URL?: string } }).env;
  // `!== undefined` (not `||`) so an explicitly empty value means same-origin
  // requests. Without a build-time value, an HTTPS page defaults to same-origin
  // instead of an unreachable `http://localhost:3000`.
  if (env?.VITE_API_BASE_URL !== undefined) return env.VITE_API_BASE_URL;
  return isHttpsPage() ? '' : 'http://localhost:3000';
}

/** Normalizes a user-entered server address. Returns '' for blank input. */
export function normalizeServerUrl(raw: string): string {
  let url = raw.trim();
  if (!url) return '';
  // Pasted addresses often come from prose and end with sentence punctuation.
  // It is not part of a server base URL and otherwise makes the health check
  // target a different host/port path.
  url = url.replace(/[.,;]+$/, '');
  // Strip trailing slashes so http://host:3000/ becomes http://host:3000.
  // Apply punctuation cleanup twice so values such as `host:3000./` are also
  // normalized without preserving either delimiter.
  url = url.replace(/\/+$/, '').replace(/[.,;]+$/, '').replace(/\/+$/, '');
  // Add a protocol if missing. HTTPS pages default to https:// so the address
  // is usable instead of becoming mixed content; plain dev uses http://.
  if (!/^https?:\/\//i.test(url)) {
    url = `${isHttpsPage() ? 'https' : 'http'}://${url}`;
  }
  return url;
}

/** Returns the cached API base URL, falling back to the default. */
export async function getApiBaseUrl(): Promise<string> {
  if (cached) return cached;
  try {
    const stored = localStorage.getItem(SERVER_URL_KEY);
    const normalized = stored ? normalizeServerUrl(stored) : '';
    // Ignore stale plain-HTTP addresses saved while the app was served over
    // HTTPS; they would fail every request as mixed content.
    const usable = normalized && !isMixedContentUrl(normalized) ? normalized : '';
    cached = usable || getDefaultServerUrl();
  } catch {
    cached = getDefaultServerUrl();
  }
  return cached;
}

/** Persists a server URL and updates the in-memory cache. */
export async function setApiBaseUrl(raw: string): Promise<string> {
  const normalized = normalizeServerUrl(raw);
  if (!normalized) {
    throw new Error('Server address cannot be empty');
  }
  if (isMixedContentUrl(normalized)) {
    throw new Error('This page is served over HTTPS. Use an https:// server address.');
  }
  localStorage.setItem(SERVER_URL_KEY, normalized);
  cached = normalized;
  logEvent('info', 'server', `server address set to ${normalized}`);
  return normalized;
}

/** Pings the backend `/health` endpoint to verify a server address works. */
export async function testServerConnection(raw: string): Promise<boolean> {
  const url = normalizeServerUrl(raw);
  if (!url || isMixedContentUrl(url)) return false;
  try {
    const controller = new AbortController();
    const timeout = setTimeout(() => controller.abort(), 8000);
    const res = await fetch(`${url}/health`, {
      method: 'GET',
      signal: controller.signal,
    });
    clearTimeout(timeout);
    return res.ok;
  } catch {
    return false;
  }
}
