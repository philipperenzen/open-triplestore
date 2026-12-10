/**
 * Dataset version helpers shared by the browse, SPARQL, graph and dataset pages.
 */

/** A version selector meaning "whatever is live", i.e. no snapshot pin. */
export const LIVE_SENTINELS: readonly string[] = ['', 'live', 'latest', 'current'];

/** True when the selector is empty or one of the live sentinels (no snapshot pin). */
export const isLiveVersion = (v: string | undefined | null): boolean =>
  !v || LIVE_SENTINELS.includes(v);

function verParts(v: { version?: unknown } | null | undefined): number[] {
  return String(v?.version ?? '').replace(/^v/i, '').split('.').map((n) => parseInt(n, 10) || 0);
}

/**
 * A copy of `list` ordered newest version first. Versions compare part by
 * part as numbers; missing parts count as 0 and equal versions keep their
 * input order.
 */
export function sortVersionsDesc<T extends { version?: unknown } | null | undefined>(list: readonly T[]): T[] {
  return list.slice().sort((a, b) => {
    const pa = verParts(a), pb = verParts(b);
    for (let i = 0; i < Math.max(pa.length, pb.length); i++) {
      const x = pa[i] ?? 0, y = pb[i] ?? 0;
      if (x !== y) return y - x;
    }
    return 0;
  });
}
