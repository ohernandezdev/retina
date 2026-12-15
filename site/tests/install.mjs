import assert from 'node:assert/strict';
import { execFileSync, spawnSync } from 'node:child_process';
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join, resolve } from 'node:path';
import { pathToFileURL } from 'node:url';
import { download } from '../urls.mjs';

assert.ok(process.argv[2], 'Usage: node tests/install.mjs PATH_TO_LOCAL_RELEASE');
const release = resolve(process.argv[2]);
const tmp = mkdtempSync(join(tmpdir(), 'retina-install-'));
const script = readFileSync('dist/install.sh', 'utf8');
assert.ok(script.includes(download));
const folders = { claude: '.claude', codex: '.agents', cursor: '.cursor', copilot: '.copilot', other: '.agents' };
try {
  const run = (agent, dir = release) => {
    const home = join(tmp, agent);
    mkdirSync(home, { recursive: true });
    writeFileSync(join(tmp, 'install.sh'), script.replace(download, pathToFileURL(dir).href));
    return spawnSync('sh', ['install.sh', agent], {
      encoding: 'utf8',
      cwd: tmp, env: { HOME: home, PATH: '/usr/bin:/bin', TMPDIR: tmp },
    });
  };
  const archive = readFileSync(join(release, 'SHA256SUMS.txt'), 'utf8')
    .split('\n').find(line => line.includes('linux-gnu')).split(/\s+/)[1];
  const skill = execFileSync('tar', ['-xOf', join(release, archive), 'SKILL.md']);
  for (const [agent, folder] of Object.entries(folders)) {
    const result = run(agent);
    assert.equal(result.status, 0, result.stderr);
    assert.ok(existsSync(join(tmp, agent, '.local/bin/retina')));
    assert.deepEqual(readFileSync(join(tmp, agent, folder, 'skills/retina/SKILL.md')), skill);
    assert.match(run(agent).stderr, /Already exists/);
  }
  assert.notEqual(run('invalid').status, 0);
  const bad = join(tmp, 'bad');
  mkdirSync(bad);
  writeFileSync(join(bad, 'SHA256SUMS.txt'), `${'0'.repeat(64)}  ${archive}\n`);
  writeFileSync(join(bad, archive), 'corrupt');
  rmSync(join(tmp, 'other'), { recursive: true });
  const corrupt = run('other', bad);
  assert.notEqual(corrupt.status, 0);
  assert.match(corrupt.stderr + corrupt.stdout, /FAILED/);
  assert.ok(!existsSync(join(tmp, 'other/.local/bin/retina')));
  console.log('Local Linux release installed in all five temporary homes; overwrite and bad checksum refused.');
} finally {
  rmSync(tmp, { recursive: true });
}
