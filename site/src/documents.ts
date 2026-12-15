import { site, source, repo, releases } from '../urls.mjs';
import { agent, autoScan, cases, commands, differences, failure, glibc, matches, pick, refusals,
  race, reference, release, slower, tasks, wideThreads } from './facts';

const block = (command: string, lang = 'sh') => `\n\`\`\`${lang}\n${command}\n\`\`\`\n`;
const guide = (slug: string) => `${site}docs/${slug}/`;
const docs = source + 'docs/';
const recipes = [
  [commands.duration, 'Print the duration in seconds, without a header.'],
  [commands.cuts, 'Write scene changes to `events.json`. A change in brightness is not proof of a cut. Check the frames.'],
  [commands.analyze, 'Get a short JSON index and contact sheets. Open the files in `read_first` under `out`. Use a fresh output directory: another run removes previous images.'],
  [commands.speech, 'Save a mono WAV for a transcription tool. Retina does not transcribe it.'],
  ['retina -hide_banner -vn -i in.mp4 -af volumedetect -f null -', 'Read the mean and peak volume in the log. No audio file is written.'],
  [commands.edit, 'Save a short excerpt as `clip.mp4`. `-ss` sets the start and `-t` sets the length in seconds.'],
  ['retina -i in.mp4 -vf crop=ih:ih square.mp4', 'Crop the centre of a landscape video to a square and write `square.mp4`.'],
  ['retina -i in.mp4 -i logo.png -filter_complex overlay marked.mp4', 'Place a transparent PNG at the top left of `marked.mp4`. Use an image smaller than the frame.'],
  [commands.encode, 'Write a scaled H.264 video to `out.mp4`. The encoder behind `libx264` here is OpenH264.'],
  ['retina -i in.mp4 -i right.mp4 -filter_complex hstack -an pair.mp4', 'Put videos of the same height side by side in `pair.mp4`, without sound.'],
  ['retina -i in.mp4 -vf fade=t=in intro.mp4', 'Write `intro.mp4` with the picture fading in from black.'],
  ['retina -i voice.wav -i music.wav -filter_complex "amix,loudnorm" mix.wav', 'Mix the voice and music, then normalise the loudness of `mix.wav`.'],
  [commands.gif, 'Export the opening as a short animated `out.gif` with a palette made from the clip.'],
  [commands.qa, 'Read `status` and `issues` in JSON. Check black gaps, freezes and silent audio. A FAIL also sets a nonzero exit status.'],
];
if (recipes.length !== tasks.length) throw new Error('Update recipes for the compatibility task list');
const limits = `Keep FFmpeg for x264, AV1 or MP3 encoding and for multiple audio tracks. Retina uses OpenH264 for \`libx264\`. On ${wideThreads} CPU threads, Retina was ${slower}% slower decoding HEVC.`;
export { limits };

// Resolve repository links for both the HTML and the standalone Markdown export.
const manual = reference.slice(reference.indexOf('Retina has two front ends:'))
  .replace(/## Development[\s\S]*/, '')
  .replace(/\]\((?!#)([^)]+)\)/g, (_, path) => `](${new URL(path, docs).href})`);
const platforms = pick(release, /(From source \(Rust [^:]+):/).replace(/\s+/g, ' ');
const cargo = pick(release, /^(cargo install .+)$/m).replace(/https:\S+/, repo);

const homebrew = `## Homebrew

On macOS (Apple Silicon and Intel) and Linux x86-64, Homebrew installs the binary and puts \`SKILL.md\` in the formula’s \`share/retina/\` folder.
${block('brew install ohernandezdev/tap/retina')}`;

export const tagline = 'FFmpeg’s command line, built for AI agents.';
export const result = `Across ${agent.count} questions about ${agent.resolution} video, Claude with Retina used ${agent.fewer}% fewer tokens and finished about ${agent.faster}× faster with a GPU than with CPU-only FFmpeg, with no clear difference in accuracy.`;
export const examples = [
  ['Skim a recording', 'Open the images in read_first. Use a fresh output directory for each run.', commands.analyze],
  ['Get cut times as JSON', 'Save scene changes to events.json instead of parsing the log.', commands.cuts],
  ['Check a render', 'Look for black gaps, freezes and silent audio. Get a status and a list of issues.', commands.qa],
];
export const strips = [
  { tool: 'retina', device: 'GPU', frames: [
    ['re_sheet', 'Wide overview from the castle to the aqueduct and the cathedral'],
    ['re_s2', 'Closer sequence of the streets and snow-covered cathedral'],
    ['re_f', 'Consecutive frames of the flash and fade into the cathedral shot'],
  ] },
  { tool: 'ffmpeg', device: 'CPU', frames: [
    ['ff_shots', 'Selected scene changes, including title cards and white flashes'],
    ['ff_sheet', 'Timed overview of the castle, cathedral and aqueduct'],
    ['ff_w', 'Narrow time window around the fade to the cathedral'],
  ] },
] as const;
export const footage = 'https://www.youtube.com/watch?v=Xx-5LK-nin8';
export const licence = 'https://creativecommons.org/licenses/by/4.0/';
const raceTable = `No agent or GPU here. Both tools processed ${race.clip} on ${race.threads} CPU threads. Each bounce on the home page lasts the median time of ${race.runs} runs. These timings describe this clip and machine.

| Job | Retina | FFmpeg ${race.version} | Retina advantage |
| --- | --- | --- | --- |
${race.lanes.map(lane => `| ${lane.name} | ${lane.retina} s | ${lane.ffmpeg} s | ${lane.faster}× faster |`).join('\n')}

[Timing setup and other codecs](${docs}bench/speed-final.md)`;
export const pages = [
  {
    slug: 'start', title: 'Start in one minute',
    description: 'Install Retina, check a clip and open the first contact sheet.',
    body: `${homebrew}
## Agent installer

[Choose your agent and system](${site}#install). Copy the prompt into a local chat with terminal access. Review the script before approving it. The page itself cannot install software.

Open a new terminal in a directory with a video named \`in.mp4\`. Check its duration:
${block(commands.duration)}
The result is a single number in seconds. Use \`retina probe\` in place of \`ffprobe\`, and \`retina\` in place of \`ffmpeg\`.

## See what changed
${block(commands.analyze)}
Open the pictures named in \`read_first\`, relative to \`out\`. The full index is in \`out/manifest.json\`. Use a new output directory for every run: Retina removes previous images there.

## If the command is missing

If you used the agent installer, look for \`retina\` under \`~/.local/bin\` or \`retina.exe\` under \`%LOCALAPPDATA%\\Programs\\retina\`. Add the folder to your PATH if needed, then restart your agent.

[Release archives](${releases}) cover Linux x86-64 (glibc ${glibc}), macOS (Apple Silicon and Intel), and Windows x86-64. On Linux ARM, build from source for now. The [installation guide](${docs}INSTALL.md) also has manual commands for the binary alone.

## Build from source

${platforms}:
${block(cargo)}
The Git URL matters. For the skill, see [Use it with your agent](${guide('agent')}).`,
  },
  {
    slug: 'agent', title: 'Use it with your agent',
    description: 'Give a local agent a clip and ask for evidence it can show you.',
    body: `${block('Open in.mp4 with Retina. Find the first cathedral shot. Show the frame before the cut, the frame after it and the timestamp. If you cannot tell, say so.', 'text')}
Replace the file and the subject. Give your agent access to that file, a terminal and an image viewer. Start with a fresh output directory.

## Give it the skill

The [install prompt](${site}#install) asks your agent to install both the binary and the bundled [skill](${source}skills/retina/SKILL.md). A skill is a Markdown guide to commands, not a decoder. Restart your agent after installing.

If you already have the binary, place the release’s \`SKILL.md\` under \`skills/retina/\` inside your personal agent folder: \`.claude\` for Claude Code, \`.agents\` for Codex, \`.cursor\` for Cursor or \`.copilot\` for GitHub Copilot. Other agents must support the chosen skill directory.

## Start wide, then check the frames
${block(commands.analyze)}
Open the recommended images, not every frame. Find a likely interval. For a hard cut, look at the detector times:
${block(commands.cuts)}
Check the pictures on both sides. A fade can start before the detector fires. For small text, inspect a full-resolution crop instead of guessing from a thumbnail.

## If a command fails

Exit ${failure} in FFmpeg mode names an unsupported option or filter. Change the command rather than retrying it unchanged. Check [what works](${guide('compatibility')}).`,
  },
  {
    slug: 'recipes', title: 'Recipes by task',
    description: 'Replace in.mp4 with your file. Run each example in a fresh directory.',
    body: recipes.map(([command, output], index) => `## ${tasks[index]}\n${block(command)}\n${output}`).join('\n\n'),
  },
  {
    slug: 'compatibility', title: 'What works and what does not',
    description: 'Check your build before relying on an encoder, filter or format.',
    body: `${block('retina -filters\nretina -encoders\nretina -h encoder=aac\nretina -formats')}
In FFmpeg mode, an unknown filter or option is named and stops the command with exit ${failure}. Some options have no effect. Buffer hints can pass silently; \`-tune film\` warns. [Check the option list](${guide('reference')}#ffmpeg-command-line-options-without-effect-and-refused-ones).

## Inputs and outputs

${pick(release, /(- \*\*Inputs:\*\*[\s\S]+?)(?=\n- \*\*GPU decoding)/)}

With encoded video, Retina refuses \`-c:a copy\` alongside \`-shortest\`, \`-frames:v\` or \`-fs\` (exit 69). Use \`-c:a aac -shortest\` to end the audio with a frame-limited video.

## When to use FFmpeg

${limits}

${pick(release, /(- VP8 and VP9 encoding[\s\S]+?)(?=\n- The documented output)/).replaceAll('REFERENCE.md#', guide('reference') + '#')}

## What a match means

In the recorded run of ${cases} cases against FFmpeg ${race.version}, ${matches} matched within the tolerance of each test. That does not mean the files are byte for byte identical or have the same timestamps. [Read the ${differences} documented differences and ${refusals} expected refusals](${docs}bench/compat-fast.md).`,
  },
  {
    slug: 'long-videos', title: 'Long videos',
    description: 'Skim the recording first. Decode every frame only when you need an exact answer.',
    body: `${block('retina analyze in.mp4 --scan keys --out skim --json --brief')}
Open the files in \`read_first\` under \`skim\`. This is a map, not a cut list. A key-frame scan can miss a short flash, a cut or a stutter.

## When the default changes

From ${autoScan} on, automatic scanning normally uses key frames. Motion analysis and the UI and gameplay profiles still read every frame.

## Check exact events
${block('retina analyze in.mp4 --scan full --out full --json --brief')}
Use a new folder. The full scan takes longer. Look in \`full/manifest.json\` for events, coverage and warnings. A long shot list can move to \`shots.json\`.

## Fit the answer into context

\`--budget-tokens\` limits the estimated cost of the images and manifest. If the sheets do not fit, Retina can return a smaller overview. Check \`notes\` before assuming an event was absent.

[Key-frame measurements](${docs}bench/long-video.md) · [All scan options](${guide('reference')}#retina-analyze)`,
  },
  {
    slug: 'benchmark', title: 'Benchmark',
    description: 'What changed when Claude used Retina, and what the stopwatch cannot tell you.',
    body: `## When does the cathedral shot start?

Both setups found **${agent.answer}**. With Retina and a GPU, Claude used ${agent.retina.tokens} tokens and took ${agent.retina.seconds} s. With CPU-only FFmpeg, it used ${agent.ffmpeg.tokens} tokens and took ${agent.ffmpeg.seconds} s. Those are averages of two runs per tool, adjusted for machine load. [See the pictures](${site}#cathedral).

## Across the question set

${result}

Claude Code answered each question twice per tool. Both setups had a guide to making sheets and crops. Claude chose the commands. The time includes thinking and tool calls, not just decoding.

## How much was the GPU?

FFmpeg had no GPU access in this test. Both tools can use GPUs. Hardware decoding explained about ${agent.gpuShare}% of the time saved. Without it, Claude used ${agent.cpuFewer}% fewer tokens with Retina, but the test did not establish a speed advantage.

## What could change the result?

These were earlier builds. The Retina guide was revised after mistakes on some questions, including the cathedral. The accuracy comparison uses corrected answer labels. With a GPU, Retina still took longer on ${agent.longer} questions and used more tokens on ${agent.more}.

[Method and scores](${docs}BENCHMARK.md) · [Every question](${docs}benchmark/agent-r2-questions.md) · [CPU-only run](${docs}bench/agentbench-cpu.md)

## The race is a different test

${raceTable}`,
  },
  {
    slug: 'reference', title: 'Full reference',
    description: 'Command syntax, options, return values, formats and platform limits.',
    body: `${block(commands.duration)}\n${manual}`,
  },
].map(page => ({ ...page, body: page.body.trim(), url: `docs/${page.slug}/` }));

export const markdown = pages.map(page => ({
  slug: page.slug, title: page.title,
  text: `# ${page.title}\n\n${page.description}\n\n${page.body}\n`,
}));
markdown.unshift({
  slug: 'index', title: 'Retina',
  text: `# Retina

${tagline}

${result}

${homebrew}
## Agent installer

[Choose an agent and desktop system](${site}#install). Review the installer before running it. It checks the release archive against SHA256SUMS.txt, then installs the binary and bundled skill without replacing existing files.

[Linux and macOS installer](${site}install.sh) · [Windows installer](${site}install.ps1) · [Releases](${releases})

## Retina vs FFmpeg

${raceTable}

## When does the cathedral shot start?

Both found it at ${agent.answer}. Mean of two runs per tool, adjusted for machine load:

${strips.map(({ tool, device, frames }) => `- ${tool} (${device}): ${agent[tool].tokens} tokens, ${agent[tool].seconds} s. ${frames.map(([name, alt]) => `[${alt}](${site}${name}.webp)`).join(' · ')} · [Cathedral at 1:20](${site}${tool}-cathedral.webp)`).join('\n')}

Without a GPU, Claude used ${agent.cpuFewer}% fewer tokens overall but wasn’t clearly faster.

## What Retina adds to FFmpeg

Write \`retina\` for \`ffmpeg\` and \`retina probe\` for \`ffprobe\`. Retina does not link, load or call FFmpeg.

${examples.map(([title, description, command]) => `### ${title}\n\n${description}\n${block(command)}`).join('\n')}
## Where FFmpeg is better

${limits}

## Documentation

${pages.map(page => `- [${page.title}](${site}docs/${page.slug}.md)`).join('\n')}

[GitHub](${repo}) · [MIT licence](${source}LICENSE)

[Segovia Spain 4k Drone](${footage}) by dr0nArt3 · [CC BY 4.0](${licence}) · Frames scaled and labelled.
`,
});
