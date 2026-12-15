import assert from 'node:assert/strict';
import { readFileSync, existsSync, readdirSync } from 'node:fs';
import { base, source, site, download } from '../urls.mjs';

const read = path => readFileSync(path, 'utf8');
const docs = path => read('../docs/' + path + '.md');
const html = read('dist/index.html');
const text = html.replace(/<script\b[^>]*>[\s\S]*?<\/script>/g, '').replace(/<[^>]+>/g, ' ').replace(/\s+/g, ' ');
const bench = read('dist/docs/benchmark.md');
const speed = docs('bench/speed-final');
const method = docs('BENCHMARK');
const questions = docs('benchmark/agent-r2-questions');
const compat = docs('bench/compat-fast');
const value = (input, pattern) => {
  const match = input.match(pattern);
  assert.ok(match, `Missing source: ${pattern}`);
  return match[1];
};
const check = (expected, output = text) => assert.ok(output.includes(expected), `Missing: ${expected}`);

for (const name of ['install.sh', 'install.ps1']) {
  check('](' + site + name + ')', docs('INSTALL'));
  const script = read('dist/' + name);
  check(download, script);
  assert.ok(!script.includes('@DOWNLOAD@'));
}
assert.ok(!docs('INSTALL').includes('site/src/install.'));

const lanes = [...html.matchAll(/data-time="([^"]+)"/g)].map(m => m[1]);
const rows = [...speed.matchAll(/^\| VP9 \| (.+?) \| ([\d.]+) .*?\| ([\d.]+) /gm)];
for (const job of ['sheet', '`scdet`', 'full decode']) {
  const [, , ffmpeg, retina] = rows.find(m => m[1] === job);
  assert.deepEqual(lanes.splice(0, 2), [retina, ffmpeg]);
  const faster = `${(ffmpeg / retina).toFixed(1)}× faster`;
  check(faster);
  check(`| ${retina} s | ${ffmpeg} s | ${faster} |`, bench);
}
assert.equal(lanes.length, 0);
check(`${value(speed, /VP9: first (\d+ s)/)} of ${value(speed, /Clips \((\d+K)\)/)} VP9 · CPU only, ${value(speed, /## Speed: (\d+) threads/)} threads`);
const hevc = speed.split('## Speed: ')[2].split('\n').find(line => line.startsWith('| HEVC | full decode')).split('|');
// Use the published relative time: the seconds columns are independently rounded.
check(`${Math.round((Number(hevc[6]) - 1) * 100)}% slower`);
const q = questions.split('\n').find(line => line.startsWith('| seg_when_cathedral |')).split('|').map(s => s.trim());
const calibration = value(questions, /calibration factor \(([\d.]+)\)/);
check(`${q[6]} tokens · ${Math.round(q[10] / calibration)} s`);
check(`${q[8]} tokens · ${q[12]} s`);
const count = value(method, /All (\d+) questions/);
const tokens = value(method, /(\d+) % fewer tokens/);
const elapsed = JSON.parse(read('../docs/benchmark/agent-r2-results.json')).all.wall_ratio_cal[0];
const cpu = value(docs('bench/agentbench-cpu'), /Tokens, total.*ratio \*\*([\d.]+)/);
for (const output of [text, bench]) {
  check(`${count} questions`, output);
  check(`${tokens}% fewer tokens`, output);
  check(`about ${Math.round(1 / elapsed)}× faster with a GPU`, output);
  check(`${Math.round((1 - cpu) * 100)}% fewer tokens`, output);
}
const jobs = [...compat.matchAll(/^\| \d+ \| ([^|]+) \|/gm)].map(m => m[1]);
for (const name of ['ffmpeg', 'retina']) {
  check(`src="${base}${name}-cathedral.webp"`, html);
}
const recipes = read('dist/docs/recipes.md');
assert.deepEqual([...recipes.matchAll(/^## (.*)$/gm)].map(m => m[1]), jobs);
assert.equal(recipes.match(/^retina /gm).length, jobs.length);
check(`All ${jobs.length} recipes`);

function verify(href, current) {
  const url = new URL(href, current);
  if (url.href.startsWith(source)) {
    const path = url.href.slice(source.length).split('#')[0];
    assert.ok(existsSync('../' + path), `Missing repository link: ${path}`);
  }
  if (url.origin !== new URL(site).origin) return;
  assert.ok(url.pathname.startsWith(base), `Outside base: ${href}`);
  const path = 'dist/' + url.pathname.slice(base.length) + (url.pathname.endsWith('/') ? 'index.html' : '');
  assert.ok(existsSync(path), `Missing: ${path} from ${current}`);
  if (url.hash) check(`id="${url.hash.slice(1)}"`, read(path));
}
for (const path of readdirSync('dist', { recursive: true })) {
  const current = new URL(path, site);
  if (path.endsWith('.html')) {
    for (const [, href] of read('dist/' + path).matchAll(/(?:href|src)="([^"]+)"/g)) verify(href, current);
  } else if (path.endsWith('.md') || path === 'llms.txt') {
    for (const [, href] of read('dist/' + path).matchAll(/\]\((https:[^)]+)\)/g)) verify(href, current);
  }
}
for (const { url } of JSON.parse(read('dist/search.json'))) verify(url, site);
console.log(`Checked race medians, agent results, ${jobs.length} tasks and static links.`);
