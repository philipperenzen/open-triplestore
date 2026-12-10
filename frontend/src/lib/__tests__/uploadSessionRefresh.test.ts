/**
 * Uploads and SPARQL updates after a page reload.
 *
 * Sessions are HttpOnly cookies. After a reload the in-memory tokens are gone
 * while the cookies may still be valid, so an expired access cookie must make
 * these calls renew the session once and try again, like every other call.
 */

import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest';
import { setTokens, clearTokens, bulkImport, sparqlUpdate } from '../api.js';

const json = (body: unknown, status = 200) =>
  new Response(JSON.stringify(body), { status, headers: { 'Content-Type': 'application/json' } });

const expiredSession = () => new Response('Invalid or expired token', { status: 401 });

const isRefresh = (call: unknown[]) => String(call[0]).includes('/api/auth/refresh');

const authorization = (call: unknown[]) =>
  ((call[1] as RequestInit).headers as Record<string, string>)['Authorization'];

const calls = [
  ['bulkImport', () => bulkImport([{ file: new Blob(['<a> <b> <c> .']), filename: 'a.ttl' }])],
  ['sparqlUpdate', () => sparqlUpdate('INSERT DATA {}')],
] as const;

describe.each(calls)('%s without in-memory tokens', (_name, call) => {
  let fetchSpy;
  let expired = 0;
  const onExpired = () => {
    expired += 1;
  };

  beforeEach(() => {
    fetchSpy = vi.spyOn(globalThis, 'fetch');
    expired = 0;
    clearTokens();
    window.addEventListener('auth-expired', onExpired);
  });

  afterEach(() => {
    window.removeEventListener('auth-expired', onExpired);
    fetchSpy.mockRestore();
    clearTokens();
  });

  it('renews the session from the cookie once and repeats the call', async () => {
    fetchSpy
      .mockResolvedValueOnce(expiredSession())
      .mockResolvedValueOnce(json({ access_token: 'fresh', refresh_token: 'refresh-2' }))
      .mockResolvedValueOnce(json({ ok: true }));

    await expect(call()).resolves.toBeTruthy();

    expect(fetchSpy).toHaveBeenCalledTimes(3);
    expect(fetchSpy.mock.calls.filter(isRefresh)).toHaveLength(1);
    // The repeat goes to the same place, now with the renewed token.
    expect(String(fetchSpy.mock.calls[2][0])).toBe(String(fetchSpy.mock.calls[0][0]));
    expect(authorization(fetchSpy.mock.calls[2])).toBe('Bearer fresh');
    expect(expired).toBe(0);
  });

  it('fails with the 401 and does not send an anonymous caller to the login page', async () => {
    fetchSpy
      .mockResolvedValueOnce(expiredSession())
      .mockResolvedValueOnce(new Response('Unauthorized', { status: 401 }));

    await expect(call()).rejects.toMatchObject({ status: 401 });

    expect(fetchSpy.mock.calls.filter(isRefresh)).toHaveLength(1);
    expect(expired).toBe(0);
  });
});

describe('sparqlUpdate by a caller holding a token', () => {
  let fetchSpy;
  let expired = 0;
  const onExpired = () => {
    expired += 1;
  };

  beforeEach(() => {
    fetchSpy = vi.spyOn(globalThis, 'fetch');
    expired = 0;
    window.addEventListener('auth-expired', onExpired);
  });

  afterEach(() => {
    window.removeEventListener('auth-expired', onExpired);
    fetchSpy.mockRestore();
    clearTokens();
  });

  it('is told the session is over when it cannot be renewed', async () => {
    setTokens('stale', 'refresh');
    fetchSpy
      .mockResolvedValueOnce(expiredSession())
      .mockResolvedValueOnce(new Response('Unauthorized', { status: 401 }));

    await expect(sparqlUpdate('INSERT DATA {}')).rejects.toMatchObject({ status: 401 });

    expect(expired).toBe(1);
  });
});
