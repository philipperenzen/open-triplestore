/**
 * Version helpers shared by the dataset pages. These pin the behaviour of the
 * four page-local copies of `verParts` + sort and of the restated
 * `['live', 'latest', 'current']` sentinel list.
 */
import { describe, it, expect } from 'vitest';
import { isLiveVersion, sortVersionsDesc } from '../versions.js';

const v = (version: unknown) => ({ version });
const order = (list: { version?: unknown }[]) => sortVersionsDesc(list).map((x) => x.version);

describe('isLiveVersion', () => {
  it('treats empty and missing selectors as live', () => {
    expect(isLiveVersion('')).toBe(true);
    expect(isLiveVersion(null)).toBe(true);
    expect(isLiveVersion(undefined)).toBe(true);
  });
  it('treats the live/latest/current sentinels as live', () => {
    expect(isLiveVersion('live')).toBe(true);
    expect(isLiveVersion('latest')).toBe(true);
    expect(isLiveVersion('current')).toBe(true);
  });
  it('treats a real version as pinned', () => {
    expect(isLiveVersion('1.0.0')).toBe(false);
    expect(isLiveVersion('v2')).toBe(false);
  });
  it('matches sentinels case-sensitively (as every page copy did)', () => {
    expect(isLiveVersion('Live')).toBe(false);
    expect(isLiveVersion('LATEST')).toBe(false);
  });
});

describe('sortVersionsDesc', () => {
  it('sorts numerically, newest first', () => {
    expect(order([v('1.2.0'), v('1.10.0'), v('1.9.0')])).toEqual(['1.10.0', '1.9.0', '1.2.0']);
  });
  it('ignores a leading v in any case', () => {
    expect(order([v('v1.0'), v('V2.0'), v('1.5')])).toEqual(['V2.0', '1.5', 'v1.0']);
  });
  it('pads missing parts with zero, so 1.0 and 1.0.0 tie and keep input order', () => {
    expect(order([v('1.0'), v('1.0.0')])).toEqual(['1.0', '1.0.0']);
    expect(order([v('1.0.0'), v('1.0')])).toEqual(['1.0.0', '1.0']);
    expect(order([v('1'), v('1.0.1')])).toEqual(['1.0.1', '1']);
  });
  it('reads a non-numeric part as zero', () => {
    expect(order([v('1.x'), v('1.1')])).toEqual(['1.1', '1.x']);
    expect(order([v('abc'), v('0.0.1')])).toEqual(['0.0.1', 'abc']);
  });
  it('uses parseInt, so a suffix after the digits is ignored', () => {
    expect(order([v('1.2-beta'), v('1.3')])).toEqual(['1.3', '1.2-beta']);
    expect(order([v('1.2-beta'), v('1.2.0')])).toEqual(['1.2-beta', '1.2.0']);
  });
  it('treats a missing or null version as 0', () => {
    expect(order([{}, v('0.1'), v(null)])).toEqual(['0.1', undefined, null]);
  });
  it('does not mutate the input', () => {
    const input = [v('1.0'), v('2.0')];
    sortVersionsDesc(input);
    expect(input.map((x) => x.version)).toEqual(['1.0', '2.0']);
  });
  it('returns an empty list for an empty list', () => {
    expect(sortVersionsDesc([])).toEqual([]);
  });
});
