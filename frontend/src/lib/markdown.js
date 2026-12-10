// Markdown rendering for the in-app documentation (`/api/docs` bodies).
//
// Parses CommonMark/GFM with `marked`, sanitizes the result with DOMPurify,
// then post-processes it to:
//   1. give every heading a stable slug `id` so the "on this page" rail can
//      scroll-spy and deep-link to it (#anchor), and
//   2. rewrite the repo-relative `*.md` links the built-in docs use (e.g.
//      `dcat.md#frag`) into in-app `/docs/<slug>` routes.
// Returns the clean HTML plus a flat heading list (the table of contents).

import { marked } from 'marked';
import DOMPurify from 'dompurify';
import { highlightRdf, highlightJson, highlightXml } from './resultHighlight.js';
import { withBase } from './basePath';

marked.setOptions({ gfm: true, breaks: false });

// SPARQL keywords the (Turtle-oriented) RDF highlighter should also flag.
const SPARQL_KEYWORDS = new Set([
  'SELECT', 'CONSTRUCT', 'ASK', 'DESCRIBE', 'WHERE', 'FROM', 'NAMED', 'PREFIX',
  'BASE', 'OPTIONAL', 'UNION', 'MINUS', 'GRAPH', 'SERVICE', 'FILTER', 'BIND',
  'VALUES', 'UNDEF', 'ORDER', 'BY', 'GROUP', 'HAVING', 'LIMIT', 'OFFSET',
  'DISTINCT', 'REDUCED', 'AS', 'ASC', 'DESC', 'INSERT', 'DELETE', 'DATA',
  'WITH', 'USING', 'CLEAR', 'DROP', 'CREATE', 'LOAD', 'COPY', 'MOVE', 'ADD',
  'INTO', 'SILENT', 'DEFAULT', 'ALL', 'TO', 'NOT', 'EXISTS', 'IN', 'TRUE', 'FALSE',
]);

// Map a fenced-code language tag to a highlighter, or null to leave it plain.
function highlightFor(lang) {
  switch (lang) {
    case 'turtle': case 'ttl': case 'trig': case 'nt': case 'ntriples':
    case 'n-triples': case 'nq': case 'nquads': case 'n-quads': case 'rdf':
    case 'shacl': case 'shaclc':
      return (src) => highlightRdf(src);
    case 'sparql': case 'rq':
      return (src) => highlightRdf(src, SPARQL_KEYWORDS);
    case 'json': case 'jsonld': case 'json-ld':
      return highlightJson;
    case 'xml': case 'rdfxml': case 'rdf-xml': case 'owl':
      return highlightXml;
    default:
      return null;
  }
}

/** Highlight a SPARQL string (the RDF highlighter plus SPARQL keywords). Shared
 * with the chat's runnable query blocks so they match fenced ```sparql code. */
export function highlightSparql(src) {
  return highlightRdf(src, SPARQL_KEYWORDS);
}

/** Turn heading text into a URL-safe slug used as an `id` / hash anchor. */
export function slugify(text) {
  return String(text || '')
    .toLowerCase()
    .replace(/[^\w\s-]/g, '') // drop punctuation
    .trim()
    .replace(/[\s_]+/g, '-') // spaces / underscores → hyphen
    .replace(/-+/g, '-') // collapse repeats
    .replace(/^-+|-+$/g, ''); // trim leading / trailing hyphens
}

// A repo-relative doc link (`shacl.md`, `./dcat.md#frag`, `sub/x.md`) becomes
// `/docs/<basename>`. Absolute URLs, root-absolute paths, schemes (mailto:,
// http:) and bare `#fragment` links are left untouched.
function rewriteDocHref(href) {
  if (!href) return href;
  if (/^([a-z][a-z0-9+.-]*:|\/\/|\/|#)/i.test(href)) return href;
  const m = href.match(/^(?:\.\/)?(?:.*\/)?([^/]+?)\.md(#.*)?$/i);
  return m ? `/docs/${m[1]}${m[2] || ''}` : href;
}

// --- External media (chat) ---------------------------------------------------
// Runs on the already-sanitized, inert DOMParser document (nothing in it loads),
// so it needs no DOMPurify hook and cannot affect other DOMPurify users.

// True when `value` would make the browser contact another origin. data:/blob:
// are produced locally; anything else that is not http(s) fails closed.
function isExternalUrl(value) {
  if (!value || !String(value).trim()) return false;
  try {
    const u = new URL(String(value).trim(), window.location.href);
    if (u.protocol === 'data:' || u.protocol === 'blob:') return false;
    return u.origin !== window.location.origin;
  } catch {
    return true;
  }
}

function srcsetUrls(value) {
  return String(value || '')
    .split(',')
    .map((c) => c.trim().split(/\s+/)[0])
    .filter(Boolean);
}

// A link that loads the media only on click. Text goes in via textContent.
function mediaLink(doc, url, label, host) {
  // Already inside a link: plain text, the surrounding link is the click target.
  if (host && host.closest('a')) return doc.createTextNode(label || url);
  let web = false;
  try {
    web = /^https?:$/.test(new URL(url, window.location.href).protocol);
  } catch { /* malformed: not a link */ }
  if (!web) return doc.createTextNode(label || '');
  const a = doc.createElement('a');
  a.setAttribute('href', url);
  a.setAttribute('target', '_blank');
  a.setAttribute('rel', 'noopener noreferrer');
  a.textContent = label || url;
  return a;
}

function linkExternalMedia(doc) {
  doc.querySelectorAll('img').forEach((img) => {
    const src = img.getAttribute('src');
    const set = srcsetUrls(img.getAttribute('srcset'));
    const extSet = set.find(isExternalUrl);
    if (isExternalUrl(src) || (!src && extSet)) {
      const url = isExternalUrl(src) ? src : extSet;
      img.replaceWith(mediaLink(doc, url, img.getAttribute('alt') || url, img));
      return;
    }
    if (extSet) img.removeAttribute('srcset');
  });

  doc.querySelectorAll('source').forEach((el) => {
    const parent = el.parentElement;
    const urls = [el.getAttribute('src'), ...srcsetUrls(el.getAttribute('srcset'))];
    const ext = urls.find(isExternalUrl);
    if (!ext) return;
    // Inside video/audio an outside source becomes a link after the player.
    if (parent && /^(video|audio)$/i.test(parent.tagName) && !parent.hasAttribute('data-ext-link')) {
      parent.setAttribute('data-ext-link', ext);
    }
    el.remove();
  });

  doc.querySelectorAll('track').forEach((el) => {
    if (isExternalUrl(el.getAttribute('src'))) el.remove();
  });

  doc.querySelectorAll('video, audio').forEach((el) => {
    const src = el.getAttribute('src');
    const fallback = el.getAttribute('data-ext-link');
    el.removeAttribute('data-ext-link');
    if (isExternalUrl(el.getAttribute('poster'))) el.removeAttribute('poster');
    const url = isExternalUrl(src) ? src : !src && fallback ? fallback : '';
    if (url) el.replaceWith(mediaLink(doc, url, url, el));
  });

  // Fail closed: whatever else can fetch (<input type="image">, legacy
  // `background` on table cells, ...) loses any external loading attribute.
  doc.querySelectorAll('input[type="image" i]').forEach((el) => {
    const src = el.getAttribute('src');
    if (isExternalUrl(src)) el.replaceWith(mediaLink(doc, src, el.getAttribute('alt') || src, el));
  });
  doc.querySelectorAll('*').forEach((el) => {
    for (const name of ['src', 'poster', 'background', 'lowsrc', 'dynsrc']) {
      if (isExternalUrl(el.getAttribute(name))) el.removeAttribute(name);
    }
    if (srcsetUrls(el.getAttribute('srcset')).some(isExternalUrl)) el.removeAttribute('srcset');
  });

  // Inline styles can fetch too. Fail closed: any backslash (CSS escapes can
  // spell `url(` as `u:l(`) or any fetching function / @import drops the style.
  doc.querySelectorAll('[style]').forEach((el) => {
    const st = el.getAttribute('style') || '';
    if (st.includes('\\') || /(?:url|image-set|image|cross-fade|src)\s*\(|@import/i.test(st)) el.removeAttribute('style');
  });
}

/**
 * Render a markdown string to sanitized HTML and a heading TOC.
 * @param {string} md - markdown source
 * @param {{ breaks?: boolean, externalMedia?: 'link' }} [opts] - `breaks: true` renders a
 *   single newline as a line break (chat-friendly); the default (false) is standard
 *   markdown for docs. `externalMedia: 'link'` (chat answers) turns images, video and
 *   audio from another origin into links, so nothing is fetched until the user clicks.
 * @returns {{ html: string, headings: Array<{ id: string, text: string, level: number }> }}
 */
export function renderMarkdown(md, opts = {}) {
  const source = String(md || '');
  if (!source.trim()) return { html: '', headings: [] };

  const dirty = /** @type {string} */ (marked.parse(source, { breaks: !!opts.breaks, async: false }));
  const clean = DOMPurify.sanitize(dirty, { USE_PROFILES: { html: true }, ADD_ATTR: ['target'] });

  // Outside a DOM (SSR / non-jsdom): return sanitized HTML without a TOC.
  if (typeof DOMParser === 'undefined') return { html: clean, headings: [] };

  const doc = new DOMParser().parseFromString(clean, 'text/html');
  const headings = [];
  const used = new Map();

  doc.querySelectorAll('h1, h2, h3, h4').forEach((el) => {
    const text = (el.textContent || '').trim();
    let id = slugify(text);
    if (!id) return;
    const seen = used.get(id) || 0;
    used.set(id, seen + 1);
    if (seen > 0) id = `${id}-${seen}`;
    el.id = id;
    headings.push({ id, text, level: Number(el.tagName[1]) });
  });

  if (opts.externalMedia === 'link') linkExternalMedia(doc);

  // Make built-in docs' relative `.md` links navigate in-app, and harden any
  // link that opens a new tab.
  doc.querySelectorAll('a[href]').forEach((a) => {
    const href = a.getAttribute('href');
    // Root-absolute links are app paths: they get the sub-path base.
    const rewritten = withBase(rewriteDocHref(href));
    if (rewritten !== href) a.setAttribute('href', rewritten);
    if (a.getAttribute('target') === '_blank') a.setAttribute('rel', 'noopener noreferrer');
  });

  // Syntax-highlight fenced code blocks for known RDF/SPARQL/JSON/XML languages.
  // The highlighters escape every source character and emit only safe
  // <span class="tok-*"> wrappers (see resultHighlight.js), so injecting their
  // output here is safe.
  doc.querySelectorAll('pre > code[class]').forEach((code) => {
    const m = /(?:language|lang)-([\w-]+)/.exec(code.className);
    const fn = m && highlightFor(m[1].toLowerCase());
    if (fn) code.innerHTML = fn(code.textContent || '');
  });

  return { html: doc.body.innerHTML, headings };
}
