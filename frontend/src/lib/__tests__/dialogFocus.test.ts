// The shared dialog focus action: Tab stays inside, Escape closes through the
// callback, focus returns to the opener, and only the newest of stacked dialogs
// answers the keyboard.
import { describe, it, expect, vi, afterEach } from 'vitest';
import { dialogFocus } from '../actions/dialogFocus';

type Handle = { destroy?: () => void };
const opened: Handle[] = [];

function makeDialog(html: string, opts?: Parameters<typeof dialogFocus>[1]) {
  const el = document.createElement('div');
  el.setAttribute('role', 'dialog');
  el.innerHTML = html;
  document.body.appendChild(el);
  const handle = (dialogFocus(el, opts) ?? {}) as Handle;
  opened.push(handle);
  return { el, handle };
}

function press(target: Element | Document, key: string, init: KeyboardEventInit = {}) {
  const e = new KeyboardEvent('keydown', { key, bubbles: true, cancelable: true, ...init });
  target.dispatchEvent(e);
  return e;
}

const tick = () => new Promise<void>((r) => queueMicrotask(r));

afterEach(() => {
  while (opened.length) opened.pop()?.destroy?.();
  document.body.innerHTML = '';
});

describe('dialogFocus', () => {
  it('moves focus into the dialog, onto the initialFocus control when given', async () => {
    makeDialog('<button id="a">A</button><button id="b" class="pick">B</button>', { initialFocus: '.pick' });
    await tick();
    expect(document.activeElement?.id).toBe('b');
  });

  it('focuses the first control by default and leaves focus alone if something inside already has it', async () => {
    const first = makeDialog('<input id="x"><button id="y">Y</button>');
    await tick();
    expect(document.activeElement?.id).toBe('x');
    first.handle.destroy?.();
    document.body.innerHTML = '';

    const el = document.createElement('div');
    el.innerHTML = '<button id="p">P</button><input id="q">';
    document.body.appendChild(el);
    (el.querySelector('#q') as HTMLElement).focus();
    opened.push((dialogFocus(el, undefined) ?? {}) as Handle);
    await tick();
    expect(document.activeElement?.id).toBe('q');
  });

  it('wraps Tab from the last control to the first and Shift+Tab the other way', async () => {
    const { el } = makeDialog('<button id="a">A</button><button id="b">B</button><button id="c" disabled>C</button>');
    await tick();
    const a = el.querySelector('#a') as HTMLElement;
    const b = el.querySelector('#b') as HTMLElement;

    b.focus();
    const forward = press(b, 'Tab');
    expect(forward.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(a);

    a.focus();
    const back = press(a, 'Tab', { shiftKey: true });
    expect(back.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(b);
  });

  it('lets Tab through in the middle of the dialog', async () => {
    const { el } = makeDialog('<button>A</button><button id="m">M</button><button>Z</button>');
    await tick();
    (el.querySelector('#m') as HTMLElement).focus();
    expect(press(el.querySelector('#m') as HTMLElement, 'Tab').defaultPrevented).toBe(false);
  });

  it('pulls Tab back in when focus has drifted outside the dialog', async () => {
    const outside = document.createElement('button');
    document.body.appendChild(outside);
    const { el } = makeDialog('<button id="a">A</button><button id="b">B</button>');
    await tick();
    outside.focus();
    const e = press(outside, 'Tab');
    expect(e.defaultPrevented).toBe(true);
    expect(document.activeElement).toBe(el.querySelector('#a'));
  });

  it('skips hidden controls when finding the ends', async () => {
    const { el } = makeDialog('<button id="a">A</button><button id="b">B</button><button id="h" hidden>H</button><button id="n" style="display:none">N</button>');
    await tick();
    const b = el.querySelector('#b') as HTMLElement;
    b.focus();
    press(b, 'Tab');
    expect(document.activeElement?.id).toBe('a');
  });

  it('closes on Escape through the callback, unless an inner control handled the key', async () => {
    const onClose = vi.fn();
    const { el } = makeDialog('<input id="i">', { onClose });
    await tick();
    const input = el.querySelector('#i') as HTMLElement;
    input.addEventListener('keydown', (e) => { if ((e as KeyboardEvent).key === 'Escape') e.preventDefault(); });
    press(input, 'Escape');
    expect(onClose).not.toHaveBeenCalled();

    const plain = makeDialog('<button id="p">P</button>', { onClose });
    await tick();
    press(plain.el.querySelector('#p') as HTMLElement, 'Escape');
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('closes on Escape pressed on the page behind the dialog', async () => {
    const onClose = vi.fn();
    makeDialog('<button>A</button>', { onClose });
    await tick();
    press(document.body, 'Escape');
    expect(onClose).toHaveBeenCalledTimes(1);
  });

  it('returns focus to the opener on destroy', async () => {
    const opener = document.createElement('button');
    document.body.appendChild(opener);
    opener.focus();
    const { handle } = makeDialog('<button id="a">A</button>');
    await tick();
    expect(document.activeElement?.id).toBe('a');
    handle.destroy?.();
    expect(document.activeElement).toBe(opener);
  });

  it('only the newest of stacked dialogs answers Escape and Tab', async () => {
    const closeOuter = vi.fn();
    const closeInner = vi.fn();
    makeDialog('<button id="o">O</button>', { onClose: closeOuter });
    await tick();
    const inner = makeDialog('<button id="i1">1</button><button id="i2">2</button>', { onClose: closeInner });
    await tick();
    press(inner.el.querySelector('#i1') as HTMLElement, 'Escape');
    expect(closeInner).toHaveBeenCalledTimes(1);
    expect(closeOuter).not.toHaveBeenCalled();

    inner.handle.destroy?.();
    await tick();
    press(document.body, 'Escape');
    expect(closeOuter).toHaveBeenCalledTimes(1);
  });

  it('follows updated options', async () => {
    const first = vi.fn();
    const second = vi.fn();
    const { el, handle } = makeDialog('<button id="a">A</button>', { onClose: first });
    await tick();
    (handle as { update?: (o: unknown) => void }).update?.({ onClose: second });
    press(el.querySelector('#a') as HTMLElement, 'Escape');
    expect(first).not.toHaveBeenCalled();
    expect(second).toHaveBeenCalledTimes(1);
  });
});

describe('dialogFocus: media and embedded content are focusable', () => {
  for (const html of [
    '<video controls></video>',
    '<audio controls></audio>',
    '<iframe title="x"></iframe>',
    '<embed type="application/pdf">',
    '<object data="x.pdf"></object>',
    '<details><summary>More</summary>text</details>',
  ]) {
    it(`Tab from a button continues into ${html}`, async () => {
      const { el } = makeDialog('<button id="a">A</button>' + html);
      await tick();
      const a = el.querySelector('#a') as HTMLElement;
      a.focus();
      expect(press(a, 'Tab').defaultPrevented).toBe(false);
    });
  }
});

describe('dialogFocus: opener is found when a child focuses itself first', () => {
  it('restores focus to the opener although an inner input took focus before the action ran', async () => {
    const opener = document.createElement('button');
    document.body.appendChild(opener);
    opener.focus();
    // Svelte runs a child's actions before the parent's: the input is focused first.
    const el = document.createElement('div');
    el.innerHTML = '<input id="i"><button>ok</button>';
    document.body.appendChild(el);
    (el.querySelector('#i') as HTMLElement).focus();
    const handle = (dialogFocus(el, undefined) ?? {}) as Handle;
    await tick();
    handle.destroy?.();
    expect(document.activeElement).toBe(opener);
  });
});

describe('dialogFocus: overlays outside the stack', () => {
  it('does not react to keys pressed inside an unconverted dialog', async () => {
    const onClose = vi.fn();
    const a = makeDialog('<button id="a1">1</button><button id="a2">2</button>', { onClose });
    await tick();
    const other = document.createElement('div');
    other.setAttribute('role', 'dialog');
    other.setAttribute('aria-modal', 'true');
    other.innerHTML = '<input id="s">';
    document.body.appendChild(other);
    const input = other.querySelector('#s') as HTMLElement;
    input.focus();

    expect(press(input, 'Escape').defaultPrevented).toBe(false);
    expect(onClose).not.toHaveBeenCalled();
    expect(press(input, 'Tab').defaultPrevented).toBe(false);
    expect(document.activeElement).toBe(input);
    expect(a.el.contains(document.activeElement)).toBe(false);
  });
});
