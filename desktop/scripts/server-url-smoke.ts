/**
 * Backend-free smoke test for server URL normalization.
 *
 * An HTTPS-hosted SPA must never keep a plain-HTTP API address (browsers block
 * it as mixed content), and addresses typed without a scheme must inherit the
 * page protocol so `finance.example.com` becomes `https://finance.example.com`.
 */

const localStorageValues = new Map<string, string>();
(globalThis as unknown as { localStorage: Storage }).localStorage = {
  getItem: (key: string) => localStorageValues.get(key) ?? null,
  setItem: (key: string, value: string) => {
    localStorageValues.set(key, value);
  },
  removeItem: (key: string) => {
    localStorageValues.delete(key);
  },
  clear: () => localStorageValues.clear(),
  key: (index: number) => Array.from(localStorageValues.keys())[index] ?? null,
  get length() {
    return localStorageValues.size;
  },
};

let protocol = 'http:';
(globalThis as unknown as { window: unknown }).window = {
  location: {
    get protocol() {
      return protocol;
    },
  },
};

import {
  getApiBaseUrl,
  getDefaultServerUrl,
  isMixedContentUrl,
  normalizeServerUrl,
  setApiBaseUrl,
  testServerConnection,
} from '../src/lib/serverConfig';

function assert(condition: boolean, message: string): void {
  if (!condition) {
    throw new Error(`FAIL: ${message}`);
  }
  console.log(`PASS: ${message}`);
}

async function expectRejects(promise: Promise<unknown>, message: string): Promise<void> {
  let rejected = false;
  try {
    await promise;
  } catch {
    rejected = true;
  }
  assert(rejected, message);
}

async function main(): Promise<void> {
  // Plain development page: scheme-less input defaults to http://.
  protocol = 'http:';
  assert(
    normalizeServerUrl('192.168.1.10:3000') === 'http://192.168.1.10:3000',
    'scheme-less address uses http:// on an http page',
  );
  assert(
    normalizeServerUrl('https://finance.example.com/') === 'https://finance.example.com',
    'explicit https address is preserved and trimmed',
  );
  assert(
    getDefaultServerUrl() === 'http://localhost:3000',
    'http dev fallback still points at localhost',
  );
  assert(!isMixedContentUrl('http://192.168.1.10:3000'), 'http is allowed on an http page');

  // HTTPS-hosted page: scheme-less input defaults to https://, explicit http is refused.
  protocol = 'https:';
  assert(
    normalizeServerUrl('finance.example.com') === 'https://finance.example.com',
    'scheme-less address uses https:// on an https page',
  );
  assert(
    isMixedContentUrl(normalizeServerUrl('http://finance.example.com')),
    'explicit http address is flagged as mixed content on an https page',
  );
  assert(
    getDefaultServerUrl() === '',
    'https page without a build-time URL defaults to same-origin',
  );
  localStorage.setItem('pudim_server_url', 'http://legacy.example.com:3000');
  assert(
    (await getApiBaseUrl()) === '',
    'stale plain-HTTP address stored on an https page is ignored',
  );
  localStorage.removeItem('pudim_server_url');
  await expectRejects(
    setApiBaseUrl('http://finance.example.com'),
    'saving an http address from an https page is rejected with a clear error',
  );
  assert(
    !(await testServerConnection('http://finance.example.com')),
    'connection test refuses mixed content without fetching',
  );
  assert(
    normalizeServerUrl('https://finance.example.com') === 'https://finance.example.com',
    'explicit https address still works on an https page',
  );
  assert(
    (await setApiBaseUrl('api.example.com')) === 'https://api.example.com',
    'saving a scheme-less address on an https page upgrades it to https://',
  );
  assert(
    (await getApiBaseUrl()) === 'https://api.example.com',
    'the saved https address is used as the API base URL',
  );
}

void main().catch((error: unknown) => {
  console.error(error);
  process.exitCode = 1;
});
