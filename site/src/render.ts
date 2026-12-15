import { Marked, Renderer, type Tokens } from 'marked';
import { base, site } from '../urls.mjs';

export function heading(text: string) {
  const title = text.replaceAll('`', '').replace(/ <video>.*$/, '');
  const id = title.toLowerCase().replace(/[^a-z0-9 -]/g, '').replace(/\s+/g, '-');
  return { title, id };
}

class DocsRenderer extends Renderer {
  headings: { title: string; id: string }[] = [];

  heading(token: Tokens.Heading) {
    const entry = heading(token.text);
    if (token.depth === 2) this.headings.push(entry);
    return super.heading(token).replace(/^<h(\d)>/, `<h$1 id="${entry.id}">`);
  }

  code(token: Tokens.Code) {
    const code = super.code(token);
    // Keep the leading hyphen with its flag when commands wrap on phones.
    const wrapped = token.lang === 'sh' ? code.replace(/(\s)(--?[a-z_][\w:-]*)/gi, '$1<span>$2</span>') : code;
    return `<div class="snippet">${wrapped}<button data-copy>Copy</button></div>`;
  }

  table(token: Tokens.Table) {
    return `<div class="table" tabindex="0" role="region" aria-label="Scrollable table">${super.table(token)}</div>`;
  }

  link(token: Tokens.Link) {
    return super.link({ ...token, href: token.href.replace(site, base) });
  }
}

export function render(body: string) {
  const renderer = new DocsRenderer();
  const html = new Marked().parse(body, { renderer, async: false });
  return { html, headings: renderer.headings };
}
