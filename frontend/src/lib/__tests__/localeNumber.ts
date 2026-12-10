// Helper for components that print counts with `Number#toLocaleString()` (the
// runtime's default locale). The digit grouping then depends on the machine:
// "98,765" under en-US, "98.765" under nl-NL, "98 765" under fr-FR. Assert the
// number the way the requirement states it - shown, and grouped for readability -
// without pinning one locale's separator.

import { expect } from 'vitest';

/**
 * Expect `text` to show `value` formatted for the runtime locale, with the digits
 * in order and, wherever the locale groups a number of this size, exactly one
 * non-digit separator before the last three digits.
 *
 * `value` must have at least four digits. Locales that do not group four-digit
 * numbers (es, pl, pt-PT) format it without a separator; that is accepted, the
 * locale-formatted string is still required verbatim.
 */
export function groupedNumberPattern(value: number): { formatted: string; grouped: RegExp } {
  const digits = String(value);
  if (!/^\d{4,}$/.test(digits)) throw new Error(`pick a value with 4+ digits, got ${value}`);
  const formatted = new Intl.NumberFormat().format(value);
  const head = digits.slice(0, -3);
  const tail = digits.slice(-3);
  const sep = /\D/.test(formatted) ? '\\D' : '';
  return { formatted, grouped: new RegExp(`(?<!\\d)${head}${sep}${tail}(?!\\d)`) };
}

export function expectGroupedNumber(text: string | null | undefined, value: number): void {
  const { formatted, grouped } = groupedNumberPattern(value);
  expect(text ?? '').toContain(formatted);
  expect(text ?? '').toMatch(grouped);
}
