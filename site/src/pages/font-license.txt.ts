import { readFileSync } from 'node:fs';

export function GET() {
  return new Response(readFileSync('node_modules/@fontsource-variable/jetbrains-mono/LICENSE', 'utf8'));
}
