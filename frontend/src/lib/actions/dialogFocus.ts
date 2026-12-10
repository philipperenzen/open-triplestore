// Svelte action for modal dialogs: keyboard focus stays inside while the dialog
// is open, Escape closes it, and focus goes back to whatever opened it.
//
//   <div role="dialog" aria-modal="true" tabindex="-1"
//        use:dialogFocus={{ onClose: cancel, initialFocus: '.modal-cancel' }}>
//
// - On mount, focus moves into the dialog (the `initialFocus` selector, else its
//   first focusable control, else the dialog itself) unless something inside it
//   already took focus, e.g. an input marked with the `autofocus` action.
// - Tab and Shift+Tab wrap around at the ends, also when focus has drifted out.
// - Escape calls `onClose`, unless an inner control already handled the key
//   (event.defaultPrevented). Leave `onClose` out when the dialog closes itself.
// - On destroy, focus returns to the element that had it before the dialog opened.
//
// Dialogs can stack (a confirmation over an edit form): only the newest one
// reacts to the keyboard.
import type { Action } from 'svelte/action';

export interface DialogFocusOptions {
  /** Called when Escape is pressed inside the topmost dialog. */
  onClose?: () => void;
  /** CSS selector, relative to the dialog, of the control to focus first. */
  initialFocus?: string;
}

const FOCUSABLE = [
  'a[href]',
  'button:not([disabled])',
  'input:not([disabled]):not([type="hidden"])',
  'select:not([disabled])',
  'textarea:not([disabled])',
  '[contenteditable="true"]',
  'audio[controls]',
  'video[controls]',
  'iframe',
  'embed',
  'object',
  'summary',
  '[tabindex]:not([tabindex="-1"])',
].join(',');

/** Open dialogs, oldest first. */
const stack: HTMLElement[] = [];

// Recent focus targets, newest last. Svelte runs a child's actions before its
// parent's, so an input that focuses itself on mount has focus by the time this
// action runs; the opener is then the latest target outside the dialog.
const recentFocus: HTMLElement[] = [];
if (typeof document !== 'undefined') {
  document.addEventListener('focusin', (e) => {
    if (!(e.target instanceof HTMLElement)) return;
    recentFocus.push(e.target);
    if (recentFocus.length > 12) recentFocus.shift();
  });
}

function findOpener(node: HTMLElement): HTMLElement | null {
  const active = document.activeElement;
  if (active instanceof HTMLElement && active !== document.body && !node.contains(active)) return active;
  for (let i = recentFocus.length - 1; i >= 0; i--) {
    const el = recentFocus[i];
    if (el.isConnected && !node.contains(el)) return el;
  }
  return null;
}

function focusables(root: HTMLElement): HTMLElement[] {
  return Array.from(root.querySelectorAll<HTMLElement>(FOCUSABLE)).filter((el) => {
    if (el.hidden || el.closest('[hidden]') || el.closest('[aria-hidden="true"]')) return false;
    const style = getComputedStyle(el);
    return style.display !== 'none' && style.visibility !== 'hidden';
  });
}

export const dialogFocus: Action<HTMLElement, DialogFocusOptions | undefined> = (node, params) => {
  let options: DialogFocusOptions = params ?? {};
  const previous = findOpener(node);
  if (!node.hasAttribute('tabindex')) node.setAttribute('tabindex', '-1');
  stack.push(node);

  const isTop = () => stack[stack.length - 1] === node;

  function trapTab(e: KeyboardEvent) {
    const items = focusables(node);
    if (items.length === 0) {
      e.preventDefault();
      node.focus();
      return;
    }
    const first = items[0];
    const last = items[items.length - 1];
    const active = document.activeElement;
    const inside = active instanceof Node && node.contains(active);
    if (e.shiftKey) {
      if (!inside || active === first || active === node) { e.preventDefault(); last.focus(); }
    } else if (!inside || active === last) {
      e.preventDefault();
      first.focus();
    }
  }

  // Keys pressed while focus is inside the dialog.
  function onNodeKeydown(e: KeyboardEvent) {
    if (!isTop()) return;
    if (e.key === 'Tab') trapTab(e);
    else if (e.key === 'Escape' && !e.defaultPrevented && options.onClose) options.onClose();
  }

  // Keys pressed while focus sits outside the dialog (page behind it, <body>).
  function onDocumentKeydown(e: KeyboardEvent) {
    if (!isTop() || (e.target instanceof Node && node.contains(e.target))) return;
    // Another modal that is not on the stack (e.g. the app search) owns these keys.
    const other = e.target instanceof Element ? e.target.closest('[aria-modal="true"], [role="dialog"]') : null;
    if (other && other !== node && !other.contains(node)) return;
    if (e.key === 'Tab') trapTab(e);
    else if (e.key === 'Escape' && !e.defaultPrevented && options.onClose) options.onClose();
  }

  node.addEventListener('keydown', onNodeKeydown);
  document.addEventListener('keydown', onDocumentKeydown);

  // After the dialog's own children have mounted (and maybe focused something).
  let cancelled = false;
  queueMicrotask(() => {
    if (cancelled || node.contains(document.activeElement)) return;
    const target =
      (options.initialFocus ? node.querySelector<HTMLElement>(options.initialFocus) : null) ??
      focusables(node)[0] ??
      node;
    target.focus();
  });

  return {
    update(next) {
      options = next ?? {};
    },
    destroy() {
      cancelled = true;
      node.removeEventListener('keydown', onNodeKeydown);
      document.removeEventListener('keydown', onDocumentKeydown);
      const i = stack.indexOf(node);
      if (i !== -1) stack.splice(i, 1);
      if (previous && previous.isConnected) previous.focus({ preventScroll: true });
    },
  };
};
