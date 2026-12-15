import assert from 'node:assert/strict';
import { mkdir, readFile } from 'node:fs/promises';
import { chromium } from 'playwright-core';
import { preview } from 'astro';
import { base, site } from '../urls.mjs';

const shots = process.env.SHOTS;
if (shots) await mkdir(shots, { recursive: true });
const server = await preview({ server: { host: '127.0.0.1', port: 0 }, logLevel: 'error' });
const origin = `http://127.0.0.1:${server.port}`;
const home = origin + base;
let browser;
try {
  browser = await chromium.launch({ executablePath: process.env.CHROME, headless: true });
  const context = await browser.newContext({ permissions: ['clipboard-read', 'clipboard-write'] });
  const page = await context.newPage();
  page.setDefaultTimeout(5000);
  const problems = [];
  page.on('pageerror', error => problems.push(error.message));
  page.on('response', response => {
    if (response.status() >= 400) problems.push(`${response.status()} ${response.url()}`);
  });
  await context.route('**/*', route => {
    if (route.request().url().startsWith(origin + '/')) return route.continue();
    problems.push(`External request: ${route.request().url()}`);
    return route.abort();
  });
  await page.addInitScript(() => {
    window.shifts = 0;
    window.moved = [];
    new PerformanceObserver(list => {
      for (const entry of list.getEntries()) {
        if (entry.hadRecentInput) continue;
        window.shifts += entry.value;
        for (const { node, previousRect, currentRect } of entry.sources) {
          window.moved.push([node?.nodeName, node?.className, previousRect.y, currentRect.y]);
        }
      }
    }).observe({ type: 'layout-shift', buffered: true });
    // Verify the dispatch target without opening or modifying a real desktop agent.
    document.addEventListener('click', event => {
      if (event.target.id === 'open-agent') {
        event.preventDefault();
        window.opened = event.target.href;
      }
    });
  });
  const markdown = (await readFile('dist/llms.txt', 'utf8')).match(/https:[^)]+\.md/g)
    .map(href => href.slice(site.length));
  for (const path of [...markdown, 'llms.txt', 'install.sh', 'install.ps1', 'social.png', 'eye.svg']) {
    const response = await fetch(home + path);
    assert.equal(response.status, 200, path);
    assert.deepEqual(new Uint8Array(await response.arrayBuffer()), new Uint8Array(await readFile('dist/' + path)));
  }
  const paths = markdown.map(path => path.replace('index.md', '').replace('.md', '/'));
  async function visit(path) {
    const response = await page.goto(home + path);
    assert.equal(response.status(), 200);
    await page.evaluate(() => document.fonts.ready);
    await page.waitForFunction(() => document.querySelector('#theme').hasAttribute('aria-pressed'));
    const metrics = await page.evaluate(() => {
      const resources = [...performance.getEntriesByType('resource'), ...performance.getEntriesByType('navigation')];
      return {
        overflow: document.documentElement.scrollWidth - innerWidth,
        bytes: resources.filter(r => r.initiatorType !== 'img').reduce((n, r) => n + r.decodedBodySize, 0),
        shifts: window.shifts,
      };
    });
    assert.equal(metrics.overflow, 0, `Overflow: ${path} at ${page.viewportSize().width}`);
    assert.ok(metrics.bytes < 300000, `Size: ${metrics.bytes}`);
    if (metrics.shifts >= 0.01) {
      console.error(await page.evaluate(() => [navigator.platform, window.moved]));
      assert.fail(`Layout shift: ${path} at ${page.viewportSize().width} ${metrics.shifts}`);
    }
    return metrics;
  }
  async function copy(button, expected) {
    await button.click();
    await page.waitForFunction(value => navigator.clipboard.readText().then(text => text === value), expected);
  }

  await page.setViewportSize({ width: 1440, height: 940 });
  for (const path of paths) {
    const metrics = await visit(path);
    const buttons = await page.locator('.snippet button').all();
    const raw = await readFile('dist/' + markdown[paths.indexOf(path)], 'utf8');
    const examples = [...raw.matchAll(/^```[^\n]*\n([\s\S]*?)^```/gm)].map(m => m[1].trimEnd());
    assert.equal(buttons.length, examples.length);
    for (const [i, button] of buttons.entries()) {
      await copy(button, examples[i]);
    }
    console.log(path || 'Home', metrics, buttons.length, 'example copies');
    if (path) {
      await page.click('#search');
      await page.fill('[type=search]', 'silence');
      await page.waitForSelector('.results a');
      await page.click('#search-dialog button');
      await page.locator('#sections summary').click();
      await page.locator('#sections summary').click();
    }
  }
  await visit('');
  assert.equal(await page.inputValue('#system'), 'Linux');
  for (const [agent, scheme, field] of [
    ['claude', 'claude-cli://open', 'q'], ['codex', 'codex://new', 'prompt'],
    ['cursor', 'cursor://anysphere.cursor-deeplink/prompt', 'text'],
    ['copilot', 'vscode://GitHub.Copilot-Chat/chat', 'prompt'], ['other'],
  ]) {
    await page.selectOption('#agent', agent);
    for (const system of ['Linux', 'macOS', 'Windows']) {
      await page.selectOption('#system', system);
      const prompt = await page.textContent('#prompt');
      assert.ok(prompt.includes(system) && prompt.endsWith(` ${agent}`));
      const script = system === 'Windows' ? 'install.ps1' : 'install.sh';
      assert.ok(prompt.includes(site + script));
      assert.equal(await page.getAttribute('#installer', 'href'), base + script);
      await copy(page.locator('#install [data-copy]'), prompt);
      assert.equal(await page.isVisible('#open-agent'), Boolean(scheme));
      if (scheme) {
        await page.click('#open-agent');
        const link = new URL(await page.evaluate(() => window.opened));
        assert.equal(link.href.split('?')[0], scheme);
        assert.equal(link.searchParams.get(field), prompt);
      }
    }
  }
  await page.click('#install > details summary');
  assert.ok(await page.isVisible('#skill'));
  await page.click('#install > details summary');
  for (const button of await page.locator('.frames button').all()) {
    await button.click();
    await page.waitForFunction(() => document.querySelector('#viewer img').naturalWidth > 0);
    await page.click('#viewer button');
  }
  await page.click('#theme');
  await page.reload();
  assert.equal(await page.getAttribute('html', 'data-theme'), 'dark');
  await page.click('#theme');
  await page.evaluate(() => localStorage.clear());
  await page.emulateMedia({ reducedMotion: 'reduce' });
  await visit('');
  const counts = () => page.locator('.runs').allTextContents();
  assert.equal(await page.textContent('#pause'), 'Play');
  await page.click('#pause');
  await page.waitForFunction(() => Number(document.querySelector('.runs').textContent) >= 2);
  await page.click('#pause');
  const frozen = await counts();
  await page.waitForTimeout(600);
  assert.deepEqual(await counts(), frozen);
  await page.click('#pause');
  await page.evaluate(() => scrollTo(0, document.body.scrollHeight));
  await page.waitForTimeout(100);
  const offscreen = await counts();
  await page.waitForTimeout(600);
  assert.deepEqual(await counts(), offscreen);
  await page.evaluate(() => scrollTo(0, 0));
  await page.waitForFunction(value => document.querySelector('.runs').textContent !== value, offscreen[0]);
  await page.emulateMedia({ reducedMotion: 'no-preference' });

  for (const width of [320, 390, 768, 1440]) {
    await page.setViewportSize({ width, height: width === 768 ? 1024 : width > 980 ? 940 : 844 });
    for (const colorScheme of ['light', 'dark']) {
      await page.emulateMedia({ colorScheme });
      for (const path of paths) {
        const name = path.split('/')[1] || 'home';
        const capture = width !== 320 && ['home', 'start', 'recipes'].includes(name);
        if (!capture && colorScheme === 'dark') continue;
        await visit(path);
        if (capture && shots) {
          await page.evaluate(() => Promise.all([...document.images].filter(img => img.hasAttribute('src')).map(img => {
            img.loading = 'eager';
            return img.decode();
          })));
          await page.screenshot({ path: `${shots}/${name}-${width}-${colorScheme}.png`, fullPage: true });
        }
      }
    }
  }
  await page.setViewportSize({ width: 390, height: 844 });
  await visit('');
  const top = (await page.locator('.ball').first().boundingBox()).y;
  assert.ok(top < 844, `The first ball is below the fold: ${top}`);
  await page.click('#preview summary');
  assert.ok(await page.isVisible('#prompt'));
  await page.click('#preview summary');
  await copy(page.locator('#install [data-copy]'), await page.textContent('#prompt'));
  await visit('docs/start/');
  await page.click('#sections summary');
  await page.click('#sections a[href$="recipes/"]');
  await page.waitForURL('**/recipes/');
  await page.waitForFunction(() => document.querySelector('#theme').hasAttribute('aria-pressed'));
  await page.click('.jump summary');
  await page.click('.jump a[href="#export"]');
  await page.waitForURL('**/recipes/#export');
  await page.keyboard.press('/');
  await page.fill('[type=search]', 'normalise and mix');
  await page.waitForSelector('.results a[href$="#normalise-and-mix"]');
  await page.keyboard.press('Enter');
  await page.waitForURL('**/recipes/#normalise-and-mix');
  await page.click('#search');
  await page.fill('[type=search]', 'no-such-topic');
  await page.waitForSelector('#search-dialog p:text("No results")');
  await page.keyboard.press('Escape');
  await page.addInitScript(() => {
    const value = window.name;
    Object.defineProperty(navigator, 'platform', { value });
    if (value === 'Android') Object.defineProperty(navigator, 'userAgent', { value: 'Android Mobile' });
  });
  for (const [platform, system] of [['MacIntel', 'macOS'], ['Win32', 'Windows'], ['Android', '']]) {
    await page.evaluate(value => { window.name = value; }, platform);
    await visit('');
    assert.equal(await page.inputValue('#system'), system);
    if (!system) {
      assert.ok(await page.isDisabled('#install [data-copy]'));
      await page.selectOption('#system', 'Linux');
      assert.ok(await page.isHidden('#open-agent'));
      await copy(page.locator('#install [data-copy]'), await page.textContent('#prompt'));
    }
  }
  assert.equal((await context.cookies()).length, 0);
  assert.deepEqual(problems, []);
  await context.close();
  console.log('Controls, search, motion, private navigation and responsive layouts passed.');
} finally {
  await browser?.close();
  await server.stop();
}
