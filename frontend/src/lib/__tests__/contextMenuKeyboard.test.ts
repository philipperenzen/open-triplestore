/**
 * The context menu from the keyboard. Opened by a button with the keyboard it
 * used to appear at the top-left corner of the screen (a keyboard click has no
 * pointer position), leave focus on the page, and ignore the arrow keys. Given
 * the button that opened it as `anchor`, it now opens below that button, puts
 * focus on its first item, moves between items with the arrow keys, and gives
 * focus back to the button on Escape or after an item runs. Opened by the
 * pointer (no anchor) it behaves as before.
 *
 * jsdom has no layout, so where the menu is drawn on screen is not checked
 * here; what is checked is the position the menu computes and writes into its
 * style, from a stubbed button rectangle.
 */
import { describe, it, expect, vi, afterEach } from 'vitest';
import { render, screen, cleanup, fireEvent } from '@testing-library/svelte';
import { tick } from 'svelte';
import ContextMenu from '../../components/ContextMenu.svelte';

const ITEMS = [
  { label: 'Preview', action: 'preview' },
  { label: 'Download', action: 'download' },
  { divider: true },
  { label: 'Delete', action: 'delete', danger: true },
];

let trigger: HTMLButtonElement | null = null;

function makeTrigger(rect = { left: 400, top: 300, right: 422, bottom: 322 }) {
  trigger = document.createElement('button');
  trigger.textContent = 'Actions';
  document.body.appendChild(trigger);
  trigger.getBoundingClientRect = () =>
    ({ ...rect, x: rect.left, y: rect.top, width: rect.right - rect.left, height: rect.bottom - rect.top, toJSON() {} }) as DOMRect;
  trigger.focus();
  return trigger;
}

afterEach(() => {
  cleanup();
  trigger?.remove();
  trigger = null;
});

function menuItems() {
  return screen.getAllByRole('menuitem');
}

describe('ContextMenu opened from the keyboard (with an anchor)', () => {
  it('opens just below the button that opened it', async () => {
    const anchor = makeTrigger();
    const view = render(ContextMenu, { props: { visible: true, x: 0, y: 0, items: ITEMS, anchor } });
    await tick();
    const menu = view.getByRole('menu') as HTMLElement;
    expect(menu.style.left).toBe('400px');
    expect(menu.style.top).toBe('322px');
  });

  it('puts focus on the first item', async () => {
    const anchor = makeTrigger();
    render(ContextMenu, { props: { visible: true, items: ITEMS, anchor } });
    await vi.waitFor(() => expect(document.activeElement).toBe(menuItems()[0]));
  });

  it('moves focus with ArrowDown / ArrowUp (skipping dividers, wrapping) and Home / End', async () => {
    const anchor = makeTrigger();
    render(ContextMenu, { props: { visible: true, items: ITEMS, anchor } });
    const [preview, download, del] = menuItems();
    await vi.waitFor(() => expect(document.activeElement).toBe(preview));

    await fireEvent.keyDown(preview, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(download);
    await fireEvent.keyDown(download, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(del);
    await fireEvent.keyDown(del, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(preview);
    await fireEvent.keyDown(preview, { key: 'ArrowUp' });
    expect(document.activeElement).toBe(del);
    await fireEvent.keyDown(del, { key: 'ArrowUp' });
    expect(document.activeElement).toBe(download);
    await fireEvent.keyDown(download, { key: 'Home' });
    expect(document.activeElement).toBe(preview);
    await fireEvent.keyDown(preview, { key: 'End' });
    expect(document.activeElement).toBe(del);
  });

  it('closes on Escape and gives focus back to the button', async () => {
    const anchor = makeTrigger();
    const view = render(ContextMenu, { props: { visible: true, items: ITEMS, anchor } });
    await vi.waitFor(() => expect(document.activeElement).toBe(menuItems()[0]));
    await fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
    expect(view.queryByRole('menu')).toBeNull();
    expect(document.activeElement).toBe(anchor);
  });

  it('runs the focused item (items are native buttons, so Enter and Space activate them) and gives focus back', async () => {
    const anchor = makeTrigger();
    const onAction = vi.fn();
    const view = render(ContextMenu, { props: { visible: true, items: ITEMS, anchor }, events: { action: (e: CustomEvent) => onAction(e.detail) } });
    const [preview, download] = menuItems();
    await vi.waitFor(() => expect(document.activeElement).toBe(preview));
    await fireEvent.keyDown(preview, { key: 'ArrowDown' });
    expect(document.activeElement).toBe(download);
    expect(download.tagName).toBe('BUTTON');
    // A browser turns Enter / Space on a focused <button> into a click.
    await fireEvent.click(download);
    expect(onAction).toHaveBeenCalledWith('download');
    expect(view.queryByRole('menu')).toBeNull();
    expect(document.activeElement).toBe(anchor);
  });
});

describe('ContextMenu opened by the pointer (no anchor) is unchanged', () => {
  it('opens at the pointer position', async () => {
    const view = render(ContextMenu, { props: { visible: true, x: 300, y: 200, items: ITEMS } });
    await tick();
    const menu = view.getByRole('menu') as HTMLElement;
    expect(menu.style.left).toBe('300px');
    expect(menu.style.top).toBe('200px');
  });

  it('keeps clamping the pointer position to the viewport', async () => {
    const view = render(ContextMenu, { props: { visible: true, x: 5000, y: 5000, items: ITEMS } });
    await tick();
    const menu = view.getByRole('menu') as HTMLElement;
    expect(menu.style.left).toBe(`${window.innerWidth - 200 - 8}px`);
    expect(menu.style.top).toBe(`${window.innerHeight - (ITEMS.length * 34 + 16) - 8}px`);
  });

  it('leaves focus where it was', async () => {
    const outside = makeTrigger();
    const view = render(ContextMenu, { props: { visible: true, x: 10, y: 10, items: ITEMS } });
    await tick();
    await tick();
    expect(view.getByRole('menu')).toBeTruthy();
    expect(document.activeElement).toBe(outside);
  });

  it('still closes on Escape and on a click outside, without moving focus', async () => {
    const outside = makeTrigger();
    const view = render(ContextMenu, { props: { visible: true, x: 10, y: 10, items: ITEMS } });
    await tick();
    await fireEvent.keyDown(window, { key: 'Escape' });
    expect(view.queryByRole('menu')).toBeNull();
    expect(document.activeElement).toBe(outside);

    const again = render(ContextMenu, { props: { visible: true, x: 10, y: 10, items: ITEMS } });
    await tick();
    await fireEvent.click(document.body);
    expect(again.queryByRole('menu')).toBeNull();
  });
});
