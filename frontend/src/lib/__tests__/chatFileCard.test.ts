// ChatFileCard: media from another host loads only after a click on the card's
// control; media from this origin previews at once.
import { describe, it, expect, beforeAll } from 'vitest';
import { render, fireEvent, screen } from '@testing-library/svelte';
import { init, addMessages } from 'svelte-i18n';
import en from '../i18n/en.json';
import nl from '../i18n/nl.json';
import ChatFileCard from '../../components/chat/ChatFileCard.svelte';

beforeAll(() => {
  addMessages('en', en as unknown as Parameters<typeof addMessages>[1]);
  addMessages('nl', nl as unknown as Parameters<typeof addMessages>[1]);
  init({ fallbackLocale: 'en', initialLocale: 'en' });
});

const media = (c: HTMLElement) => c.querySelectorAll('img, audio, video');

describe('ChatFileCard external media', () => {
  for (const [kind, url, tag] of [
    ['image', 'https://evil.example/a.png', 'img'],
    ['audio', 'https://evil.example/a.mp3', 'audio'],
    ['video', 'https://evil.example/a.mp4', 'video'],
  ] as const) {
    it(`does not create the ${kind} element until the control is clicked`, async () => {
      const { container } = render(ChatFileCard, { file: { url, filename: `f.${url.split('.').pop()}` } });
      expect(media(container).length).toBe(0);
      expect(container.textContent).toContain('evil.example');
      await fireEvent.click(screen.getByRole('button', { name: /load/i }));
      const el = container.querySelector(tag);
      expect(el).not.toBeNull();
      expect(el!.getAttribute('src')).toBe(url);
    });
  }

  it('previews same-origin media immediately, without a control', () => {
    const { container } = render(ChatFileCard, { file: { url: '/api/files/a.png', filename: 'a.png' } });
    expect(container.querySelector('img')).not.toBeNull();
    expect(screen.queryByRole('button', { name: /load/i })).toBeNull();
  });

  it('previews a same-origin audio file immediately', () => {
    const { container } = render(ChatFileCard, { file: { url: `${window.location.origin}/a.mp3`, filename: 'a.mp3' } });
    expect(container.querySelector('audio')).not.toBeNull();
  });
});
