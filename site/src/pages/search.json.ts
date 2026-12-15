import { pages } from '../documents';
import { heading } from '../render';
import { base } from '../../urls.mjs';

export function GET() {
  const index = pages.flatMap(page => {
    const url = base + page.url;
    return [
      { title: page.title, text: page.description, url },
      ...page.body.split(/(?=^###? )/m).map(part => {
        const [line, ...body] = part.split('\n');
        const entry = heading(line.replace(/^#+ /, ''));
        const section = line.startsWith('#');
        return {
          title: section ? `${page.title} / ${entry.title}` : page.title,
          text: (section ? body.join(' ') : part).replace(/[`*|]/g, '').replace(/\s+/g, ' '),
          url: section ? `${url}#${entry.id}` : url,
        };
      }),
    ];
  });
  return Response.json(index);
}
