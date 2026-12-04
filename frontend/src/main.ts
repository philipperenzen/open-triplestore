import { mount } from 'svelte';
import { waitLocale, locale } from 'svelte-i18n';
import './lib/i18n/index.js';
import { setUiLang } from './lib/ontology/termDisplay.js';
import App from './App.svelte';
import './theme.css';
import './app.css';
import { initTheme } from './lib/theme.js';
import { initIriDisplay } from './lib/iriDisplay';
import { initServiceRegistry } from './lib/serviceRegistry.js';
import { loadRuntimeConfig } from './lib/runtimeConfig.js';
import { logBanner } from './lib/banner.js';
import { isEmbedPath } from './lib/basePath';

// Greet the console with the brand mark + wordmark.
logBanner();

// Apply the persisted/OS-derived dark-mode signal before the app mounts so
// the first paint is already in the correct theme (avoids a light-mode flash).
initTheme();

// Likewise for whether terms are labelled with prefixed names or whole IRIs,
// so the first table painted is already in the form the reader asked for.
initIriDisplay();

// Discover sibling-service addresses from the registry and re-broadcast changes as
// 'ldapps-service-change'. Opt-in: a no-op unless OTS_DISCOVERY_ENABLED is set (see vite.config.js). This
// app reaches its own backend same-origin (Vite proxy), so the client mainly powers cross-links +
// the change event. Fail-soft: localhost defaults stand.
initServiceRegistry();

// Runtime config (/config.json) — an operator's zero-rebuild way to point this
// deployment at different backends and apply branding. Unconditional (not
// gated by OTS_DISCOVERY_ENABLED): fetched once, applied as soon as it resolves, and a
// complete no-op when no config.json is present. See runtimeConfig.ts.
loadRuntimeConfig();

// Mirror the UI locale into the RDF display helpers, so a Dutch UI picks Dutch
// rdfs:labels / rdfs:comments (and an English UI picks English) everywhere the
// parsers choose one literal out of several languages. See termDisplay.ts.
locale.subscribe((tag) => setUiLang(tag));

let app: ReturnType<typeof mount>;

// /embed/* mounts a chrome-less single-viewer app for iframing by external
// sites (see EmbedApp.svelte + docs/embedding.md) — no nav, auth or polling.
// Matched on the app path, so `/ots/embed/…` counts under a sub-path deploy.
const isEmbed = isEmbedPath(window.location.pathname);

waitLocale().then(async () => {
  const Root = isEmbed ? (await import('./EmbedApp.svelte')).default : App;
  app = mount(Root, {
    target: document.getElementById('app') as HTMLElement,
    // Svelte 5.59 types `mount` with a conditional on the renderer, and the
    // tsconfig has no strictNullChecks, so `undefined` reads as a custom
    // renderer and the option becomes required. Saying it changes nothing at run time.
    renderer: undefined,
  });
});

export default app;
