import { site } from '../../urls.mjs';
import { markdown, tagline } from '../documents';

export function GET() {
  const links = markdown.map(page => `- [${page.title}](${site}${page.slug === 'index' ? '' : 'docs/'}${page.slug}.md)`);
  return new Response(`# Retina\n\n> ${tagline}\n\n## Documentation\n\n${links.join('\n')}\n`);
}
