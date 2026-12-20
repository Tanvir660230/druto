// Writes THIRD_PARTY_NOTICES.md: every Rust crate built into Druto for Windows, with its
// licence and source, plus the programs Druto downloads on first use. Run after changing
// dependencies: node scripts/notices.mjs
import { execFileSync } from 'node:child_process';
import { writeFileSync } from 'node:fs';

const meta = JSON.parse(
  execFileSync('cargo', ['metadata', '--format-version', '1', '--filter-platform', 'x86_64-pc-windows-msvc'], {
    cwd: 'src-tauri',
    maxBuffer: 256 * 1024 * 1024,
  }),
);

// Only crates in the shipped program: normal dependencies, reached from Druto itself.
const nodes = new Map(meta.resolve.nodes.map((n) => [n.id, n]));
const root = meta.resolve.root;
const seen = new Set([root]);
const queue = [root];
while (queue.length) {
  for (const d of nodes.get(queue.shift()).deps) {
    if (!d.dep_kinds.some((k) => k.kind === null) || seen.has(d.pkg)) continue;
    seen.add(d.pkg);
    queue.push(d.pkg);
  }
}
const crates = meta.packages
  .filter((p) => seen.has(p.id) && p.id !== root)
  .sort((a, b) => a.name.localeCompare(b.name) || a.version.localeCompare(b.version));

const cell = (s) => String(s || '').replace(/\|/g, '\\|');
const rows = crates.map((p) => {
  const src = p.repository || `https://crates.io/crates/${p.name}`;
  return `| ${cell(p.name)} | ${cell(p.version)} | ${cell(p.license || `see ${p.license_file}`)} | ${cell(src)} |`;
});

const text = `# Third-party notices

Druto Download Manager is built with the open-source software listed below. Each one keeps
its own licence; the full licence texts are in each project's source, at the address given.

## Programs Druto downloads on first use

Druto does not ship these. When you first download from a video site, it fetches them from
their official release pages, checks each against its published SHA-256 checksum, and keeps
them in \`%LOCALAPPDATA%\\app.druto.downloader\\tools\`. They run as separate programs.

| Program | Licence | Source |
|---|---|---|
| yt-dlp | The Unlicense (public domain) | https://github.com/yt-dlp/yt-dlp |
| FFmpeg (BtbN Windows build, GPL variant) | GNU GPL v3 or later | https://github.com/BtbN/FFmpeg-Builds, source: https://ffmpeg.org |
| Deno | MIT | https://github.com/denoland/deno |

## Crates built into Druto (${crates.length})

Generated from \`cargo metadata\` by \`scripts/notices.mjs\`.

| Crate | Version | Licence | Source |
|---|---|---|---|
${rows.join('\n')}

## Browser extension

The extension uses no third-party code.
`;

writeFileSync('THIRD_PARTY_NOTICES.md', text);
console.log(`THIRD_PARTY_NOTICES.md: ${crates.length} crates`);
