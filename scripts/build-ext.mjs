// Builds the browser extension for each place it is published, and zips each one.
//
//   dist/extension-chrome    Chrome Web Store (also Brave, Opera, Vivaldi). No YouTube: store rules.
//   dist/extension-edge      Microsoft Edge Add-ons. No YouTube: store rules.
//   dist/extension-firefox   Firefox Add-ons (background script instead of a service worker).
//   dist/extension-full      Everything, for people who load it themselves (Developer mode).
//
// Each folder also gets a zip next to it, ready to upload: dist/druto-<name>-<version>.zip
import { execFileSync } from 'node:child_process';
import { cpSync, mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from 'node:fs';

const src = 'extension';
const manifest = JSON.parse(readFileSync(`${src}/manifest.json`, 'utf8'));
const version = manifest.version;
const TAR = process.platform === 'win32' ? `${process.env.SystemRoot || 'C:\\Windows'}\\System32\\tar.exe` : 'bsdtar';
const APP_URL = 'https://github.com/Tanvir660230/druto/releases/latest';

const builds = [
  { name: 'chrome', youtube: false },
  { name: 'edge', youtube: false },
  { name: 'firefox', youtube: true, firefox: true },
  { name: 'full', youtube: true },
];

rmSync('dist', { recursive: true, force: true });
mkdirSync('dist', { recursive: true });

for (const b of builds) {
  const dir = `dist/extension-${b.name}`;
  cpSync(src, dir, { recursive: true });
  writeFileSync(
    `${dir}/config.js`,
    `// Written by scripts/build-ext.mjs for the ${b.name} build.\n` +
      `// eslint-disable-next-line no-unused-vars\n` +
      `var DRUTO = ${JSON.stringify({ build: b.name, youtube: b.youtube, appUrl: APP_URL })};\n`,
  );
  const m = structuredClone(manifest);
  if (b.firefox) {
    m.background = { scripts: ['config.js', 'background.js'] };
    m.browser_specific_settings = {
      gecko: {
        id: 'druto-download-manager@druto',
        strict_min_version: '140.0',
        // Druto sends nothing to its makers: links go only to the Druto app on the same PC.
        data_collection_permissions: { required: ['none'] },
      },
    };
  }
  writeFileSync(`${dir}/manifest.json`, `${JSON.stringify(m, null, 2)}\n`);

  // Zip with the files at the top level (the stores reject a zip with an extra folder level).
  // Windows' own tar (bsdtar) writes real zip files; GNU tar from Git Bash would not.
  const zip = `druto-${b.name}-${version}.zip`;
  execFileSync(TAR, ['-a', '-c', '-f', `../${zip}`, ...readdirSync(dir)], { cwd: dir, stdio: 'inherit' });
  if (readFileSync(`dist/${zip}`).subarray(0, 2).toString() !== 'PK') throw new Error(`dist/${zip} is not a zip file`);
  console.log(`Built ${dir} and dist/${zip}`);
}
