import { markdown } from '../documents';

export function getStaticPaths() {
  return markdown.map(page => ({
    params: { path: page.slug === 'index' ? 'index' : `docs/${page.slug}` },
    props: { text: page.text },
  }));
}

export function GET({ props }: { props: { text: string } }) {
  return new Response(props.text);
}
