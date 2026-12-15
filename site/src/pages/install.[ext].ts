import sh from '../install.sh?raw';
import ps1 from '../install.ps1?raw';
import { download } from '../../urls.mjs';

export function getStaticPaths() {
  return Object.entries({ sh, ps1 }).map(([ext, script]) => ({ params: { ext }, props: { script } }));
}

export function GET({ props }: { props: { script: string } }) {
  return new Response(props.script.replace('@DOWNLOAD@', download));
}
