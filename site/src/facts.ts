import { readFileSync, readdirSync } from 'node:fs';

const docs = '../docs/';
const read = (name: string) => readFileSync(docs + name, 'utf8');
const speed = read('bench/speed-final.md');
const benchmark = read('BENCHMARK.md');
const cpu = read('bench/agentbench-cpu.md');
const gpu = read('bench/agentbench-gpu-r2.md');
const questions = read('benchmark/agent-r2-questions.md');
const compat = read('bench/compat-fast.md');
const guide = read('benchmark/retina-guide-r2.md');
export const reference = read('REFERENCE.md');
const releaseName = readdirSync(docs).filter(name => /^RELEASE-.*\.md$/.test(name))
  .sort((a, b) => a.localeCompare(b, 'en', { numeric: true })).at(-1);
if (!releaseName) throw new Error('Missing release notes in docs/');
export const release = read(releaseName);

// Fail the build on a changed source format rather than serving stale measurements.
export function pick(text: string, pattern: RegExp) {
  const value = text.match(pattern)?.[1];
  if (!value) throw new Error(`Missing documentation field: ${pattern}`);
  return value;
}

function row(text: string, prefix: string) {
  const line = text.split('\n').find(line => line.startsWith(`| ${prefix} |`));
  if (!line) throw new Error(`Missing documentation row: ${prefix}`);
  return line.split('|').slice(1, -1).map(cell => cell.trim());
}

const threads = pick(speed, /## Speed: (\d+) threads/);
const [fast, wide] = speed.split(/## Speed: \d+ threads \(decode/);
const grid = pick(speed, /tile=(\d+x\d+)/).split('x').map(Number);
export const race = {
  clip: `${pick(speed, /VP9: first (\d+ s)/)} of ${pick(speed, /Clips \((\d+K)\)/)} VP9`,
  threads,
  runs: pick(speed, /median of (\d+) wall/),
  version: pick(speed, /`\/usr\/bin\/ffmpeg` ([\d.]+)/),
  lanes: [
    ['sheet', `${grid[0] * grid[1]}-frame storyboard`],
    ['`scdet`', 'Scan for cuts'],
    ['full decode', 'Decode every frame'],
  ].map(([job, name]) => {
    const cells = row(fast, `VP9 | ${job}`);
    const [ffmpeg, retina] = cells.slice(2, 4).map(cell => pick(cell, /^([\d.]+) /));
    return { name, ffmpeg, retina, faster: (Number(ffmpeg) / Number(retina)).toFixed(1) };
  }),
};
const hevc = row(wide, 'HEVC | full decode');
export const slower = Math.round((Number(hevc[5]) - 1) * 100);
export const wideThreads = pick(speed, /## Speed: (\d+) threads \(decode/);

const cathedral = row(questions, 'seg_when_cathedral');
const seconds = Math.floor(Number(pick(gpu, /seg_when_cathedral` .*?\(([\d.]+)\)/)));
export const agent = {
  count: pick(benchmark, /Questions\.\*\* (\d+) questions/),
  resolution: pick(benchmark, /\[(\d+K) corpus/),
  fewer: pick(benchmark, /(\d+) % fewer tokens/),
  faster: Math.round(Number(pick(benchmark, /Wall time, median.*?([\d.]+)× faster/))),
  cpuFewer: Math.round(100 * (1 - Number(pick(cpu, /Tokens, total.*ratio \*\*([\d.]+)/)))),
  gpuShare: pick(benchmark, /about (\d+) % of the wall-time gain/),
  longer: pick(benchmark, /took longer on (\d+)/),
  more: pick(benchmark, /more tokens than FFmpeg on (\d+)/),
  answer: `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`,
  retina: {
    tokens: cathedral[5],
    seconds: Math.round(Number(cathedral[9]) / Number(pick(questions, /calibration factor \(([\d.]+)\)/))),
  },
  ffmpeg: { tokens: cathedral[7], seconds: Number(cathedral[11]) },
};
export const tasks = [...compat.matchAll(/^\| \d+ \| ([^|]+) \|/gm)].map(match => match[1]);
export const cases = pick(compat, /Result: (\d+) cases/);
export const matches = pick(compat, /(\d+) same output as FFmpeg/);
export const differences = pick(compat, /(\d+) documented differences/);
export const refusals = pick(compat, /(\d+) refused/);
export const failure = pick(release, /exit\s+status (\d+)/);
export const glibc = pick(release, /\(glibc ([\d.]+\+)\)/);
export const autoScan = pick(reference, /`auto` is `keys` from (\d+ minutes)/);
export const commands = {
  duration: pick(release, /^(retina probe .+)$/m),
  encode: pick(release, /^(retina -i .+)$/m),
  analyze: pick(reference, /First read\.\*\* Run `(retina analyze [^`]+)`/).replace('food24.webm', 'in.mp4'),
  cuts: 'retina -an -i in.mp4 -vf scdet -retina_json events.json -f null -',
  qa: 'retina qa in.mp4 --json',
  speech: pick(guide, /^(retina .* speech\.wav)$/m).replace(' -y ', ' '),
  edit: pick(guide, /^(retina .* clip\.mp4)$/m).replace(' -y ', ' '),
  gif: pick(guide, /^(retina .* out\.gif)$/m).replace(' -y ', ' '),
};
