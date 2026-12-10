import { describe, it, expect } from 'vitest';
import { renderMarkdown, slugify } from '../markdown.js';

describe('slugify', () => {
  it('lowercases and hyphenates, dropping punctuation', () => {
    expect(slugify('Hello World')).toBe('hello-world');
    expect(slugify('SHACL & ShEx Validation')).toBe('shacl-shex-validation');
    expect(slugify('  spaced out  ')).toBe('spaced-out');
    expect(slugify('')).toBe('');
  });
});

describe('renderMarkdown', () => {
  it('renders headings with slug ids and returns a flat TOC', () => {
    const { html, headings } = renderMarkdown('# Title\n\n## Section One\n\ntext\n\n## Section Two');
    expect(html).toContain('id="section-one"');
    expect(headings).toEqual([
      { id: 'title', text: 'Title', level: 1 },
      { id: 'section-one', text: 'Section One', level: 2 },
      { id: 'section-two', text: 'Section Two', level: 2 },
    ]);
  });

  it('dedupes repeated heading ids', () => {
    const { headings } = renderMarkdown('## Notes\n\na\n\n## Notes\n\nb');
    expect(headings.map((h) => h.id)).toEqual(['notes', 'notes-1']);
  });

  it('renders GFM tables and fenced code blocks', () => {
    const { html } = renderMarkdown('| A | B |\n|---|---|\n| 1 | 2 |\n\n```turtle\nex:a a ex:B .\n```');
    expect(html).toContain('<table>');
    expect(html).toContain('<code');
  });

  it('strips dangerous markup', () => {
    const { html } = renderMarkdown('hi <img src=x onerror=alert(1)> <script>alert(1)</script>');
    expect(html).not.toContain('onerror');
    expect(html.toLowerCase()).not.toContain('<script');
  });

  it('rewrites repo-relative .md links to /docs routes, leaving others alone', () => {
    const { html } = renderMarkdown('[a](shacl.md) [b](./dcat.md#x) [c](https://ex.org/y.md) [d](#frag)');
    expect(html).toContain('href="/docs/shacl"');
    expect(html).toContain('href="/docs/dcat#x"');
    expect(html).toContain('href="https://ex.org/y.md"');
    expect(html).toContain('href="#frag"');
  });

  it('returns empty for blank input', () => {
    expect(renderMarkdown('')).toEqual({ html: '', headings: [] });
    expect(renderMarkdown(null)).toEqual({ html: '', headings: [] });
  });
});

describe('renderMarkdown code highlighting', () => {
  it('highlights turtle fences with token spans', () => {
    const { html } = renderMarkdown('```turtle\nex:Bridge a owl:Class ;\n  skos:prefLabel "Brug"@nl .\n```');
    expect(html).toContain('class="tok-pname"'); // ex:Bridge / owl:Class
    expect(html).toContain('class="tok-str"'); // "Brug"
    expect(html).toContain('class="tok-kw"'); // the bare predicate `a`
  });

  it('flags SPARQL keywords and tokenizes braces in sparql fences', () => {
    const { html } = renderMarkdown('```sparql\nSELECT ?s WHERE { ?s a ex:T }\n```');
    expect(html).toContain('<span class="tok-kw">SELECT</span>');
    expect(html).toContain('<span class="tok-kw">WHERE</span>');
    expect(html).toContain('class="tok-punct"'); // { } now tokenized
  });

  it('highlights json fences', () => {
    const { html } = renderMarkdown('```json\n{ "regime": "rdfs" }\n```');
    expect(html).toContain('class="tok-key"');
    expect(html).toContain('class="tok-str"');
  });

  it('leaves plain and unknown-language fences untouched', () => {
    const { html } = renderMarkdown('```\nplain\n```\n\n```bash\necho hi\n```');
    expect(html).not.toContain('class="tok-');
  });

  it('keeps highlighted code escaped (no script execution)', () => {
    const { html } = renderMarkdown('```turtle\nex:x rdfs:comment "<script>alert(1)</script>" .\n```');
    expect(html.toLowerCase()).not.toContain('<script');
    expect(html).toContain('&lt;script&gt;');
  });
});

// Chat answers: the browser must not fetch an outside host on its own. With
// `externalMedia: 'link'` an outside image becomes a link that loads on click;
// the default (documentation) rendering is unchanged.
describe('renderMarkdown externalMedia: "link" (chat)', () => {
  const chat = (md) => renderMarkdown(md, { breaks: true, externalMedia: 'link' }).html;
  const dom = (html) => new DOMParser().parseFromString(html, 'text/html').body;

  it('turns an external markdown image into a link using the alt text', () => {
    const body = dom(chat('![A bridge](https://evil.example/a.png)'));
    expect(body.querySelector('img')).toBeNull();
    const a = body.querySelector('a');
    expect(a.getAttribute('href')).toBe('https://evil.example/a.png');
    expect(a.textContent).toBe('A bridge');
    expect(a.getAttribute('target')).toBe('_blank');
    expect(a.getAttribute('rel')).toBe('noopener noreferrer');
  });

  it('uses the URL as link text when there is no alt text', () => {
    const a = dom(chat('![](https://evil.example/a.png)')).querySelector('a');
    expect(a.textContent).toBe('https://evil.example/a.png');
  });

  it('treats protocol-relative and http images as external', () => {
    for (const src of ['//evil.example/a.png', 'http://evil.example/a.png']) {
      const body = dom(chat(`![x](${src})`));
      expect(body.querySelector('img')).toBeNull();
      expect(body.querySelector('a').getAttribute('href')).toBe(src);
    }
  });

  it('keeps same-origin and relative images as <img>', () => {
    const body = dom(chat(`![a](/samples/a.png) ![b](pics/b.png) ![c](${window.location.origin}/c.png)`));
    expect(body.querySelectorAll('img').length).toBe(3);
    expect(body.querySelector('a')).toBeNull();
  });

  it('keeps locally produced data: images', () => {
    const body = dom(chat('<img src="data:image/png;base64,AAAA">'));
    expect(body.querySelector('img')).not.toBeNull();
  });

  it('handles raw HTML images, srcset and picture/source', () => {
    const body = dom(chat(
      '<img src="https://e.example/1.png" alt="one">' +
      '<img src="/ok.png" srcset="https://e.example/2.png 2x">' +
      '<picture><source srcset="https://e.example/3.png"><img src="/ok2.png"></picture>',
    ));
    expect(body.querySelector('img[src^="https://e.example"]')).toBeNull();
    expect(body.innerHTML).not.toContain('srcset');
    expect(body.innerHTML).not.toContain('<source');
    expect(body.querySelectorAll('img').length).toBe(2);
    expect(body.querySelector('a').getAttribute('href')).toBe('https://e.example/1.png');
  });

  it('replaces external video/audio with links and drops external poster, sources and tracks', () => {
    const body = dom(chat(
      '<video src="https://e.example/v.mp4" poster="https://e.example/p.png"></video>' +
      '<audio src="https://e.example/a.mp3"></audio>' +
      '<video src="/v.mp4" poster="https://e.example/p2.png"><track src="https://e.example/t.vtt"></video>',
    ));
    expect(body.innerHTML).not.toContain('e.example/p');
    expect(body.innerHTML).not.toContain('e.example/t.vtt');
    const hrefs = [...body.querySelectorAll('a')].map((a) => a.getAttribute('href'));
    expect(hrefs).toEqual(['https://e.example/v.mp4', 'https://e.example/a.mp3']);
    expect(body.querySelectorAll('video').length).toBe(1);
    expect(body.querySelector('video').getAttribute('src')).toBe('/v.mp4');
    expect(body.querySelector('audio')).toBeNull();
  });

  it('drops inline styles that would fetch a URL', () => {
    const body = dom(chat('<div style="background:url(https://e.example/b.png)">x</div>'));
    expect(body.innerHTML).not.toContain('e.example');
    expect(body.textContent).toBe('x');
  });

  it('leaves ordinary links alone', () => {
    const a = dom(chat('[site](https://ex.org/y)')).querySelector('a');
    expect(a.getAttribute('href')).toBe('https://ex.org/y');
  });

  it('does not change the documentation rendering of an external image', () => {
    const { html } = renderMarkdown('![x](https://evil.example/a.png)');
    expect(html).toContain('<img src="https://evil.example/a.png"');
  });

  it('does not leave state behind that affects a later default render', () => {
    chat('![x](https://evil.example/a.png)');
    expect(renderMarkdown('![x](https://evil.example/a.png)').html).toContain('<img');
  });
});

describe('renderMarkdown externalMedia: "link" sweeps remaining loading attributes', () => {
  const chat = (md) => renderMarkdown(md, { breaks: true, externalMedia: 'link' }).html;
  const dom = (html) => new DOMParser().parseFromString(html, 'text/html').body;
  const external = (body) =>
    [...body.querySelectorAll('*')].filter((el) =>
      ['src', 'srcset', 'poster', 'background', 'lowsrc', 'dynsrc'].some((n) => /evil\.example/.test(el.getAttribute(n) || '')));

  it('replaces an external <input type="image"> with a link', () => {
    const body = dom(chat('<input type="image" src="https://evil.example/i.png" alt="Go">'));
    expect(external(body)).toEqual([]);
    expect(body.querySelector('input')).toBeNull();
    const a = body.querySelector('a');
    expect(a.getAttribute('href')).toBe('https://evil.example/i.png');
    expect(a.textContent).toBe('Go');
  });

  it('removes an external background attribute from table cells', () => {
    const body = dom(chat('<table background="https://evil.example/t.png"><tbody><tr><td background="https://evil.example/td.png">x</td></tr></tbody></table>'));
    expect(external(body)).toEqual([]);
    expect(body.querySelector('td').textContent).toBe('x');
  });

  it('leaves same-origin input images and cell backgrounds alone', () => {
    const body = dom(chat('<input type="image" src="/a.png"><table><tbody><tr><td background="/bg.png">x</td></tr></tbody></table>'));
    expect(body.querySelector('input').getAttribute('src')).toBe('/a.png');
    expect(body.querySelector('td').getAttribute('background')).toBe('/bg.png');
  });

  it('keeps the documentation render of both unchanged', () => {
    const html = renderMarkdown('<input type="image" src="https://evil.example/i.png"><table background="https://evil.example/t.png"><tbody><tr><td>x</td></tr></tbody></table>').html;
    expect(html).toContain('src="https://evil.example/i.png"');
    expect(html).toContain('background="https://evil.example/t.png"');
  });
});

describe('renderMarkdown externalMedia: "link" style and nested anchors', () => {
  const chat = (md) => renderMarkdown(md, { breaks: true, externalMedia: 'link' }).html;
  const dom = (html) => new DOMParser().parseFromString(html, 'text/html').body;

  it('drops style attributes that use CSS escapes', () => {
    for (const st of ['background:u\\72l(https://evil.example/bg.png)', 'background:\\75rl(https://evil.example/b.png)', 'background:ur\\6c (https://evil.example/b.png)', 'background:u\\000072l(https://evil.example/b.png)']) {
      const body = dom(chat(`<p style="${st}">x</p>`));
      expect(body.querySelector('p').hasAttribute('style')).toBe(false);
    }
  });

  it('drops style attributes using image(), cross-fade() or src()', () => {
    for (const fn of ['image', 'cross-fade', 'src', 'IMAGE-SET']) {
      const body = dom(chat(`<p style="background:${fn}(x)">x</p>`));
      expect(body.querySelector('p').hasAttribute('style')).toBe(false);
    }
  });

  it('keeps harmless styles', () => {
    const body = dom(chat('<p style="color: rgb(1, 2, 3); text-align: right">x</p>'));
    expect(body.querySelector('p').getAttribute('style')).toBe('color: rgb(1, 2, 3); text-align: right');
  });

  it('keeps styles unchanged in the documentation render', () => {
    expect(renderMarkdown('<p style="background:u\\72l(https://evil.example/b.png)">x</p>').html).toContain('style=');
  });

  it('does not nest an anchor inside an anchor', () => {
    const body = dom(chat('[![x](https://evil.example/md.png)](https://evil.example/page)'));
    expect(body.querySelectorAll('a').length).toBe(1);
    const a = body.querySelector('a');
    expect(a.getAttribute('href')).toBe('https://evil.example/page');
    expect(a.textContent).toBe('x');
  });
});
