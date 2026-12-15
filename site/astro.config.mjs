import { defineConfig } from 'astro/config';
import { base, origin } from './urls.mjs';

export default defineConfig({
  site: origin,
  base,
  trailingSlash: 'always',
  build: { inlineStylesheets: 'never' },
});
