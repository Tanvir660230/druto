// Builds browser-ready copies of the extension:
//   dist/extension-chromium  (Chrome, Edge, Brave, Opera, Vivaldi)
//   dist/extension-firefox   (Firefox: background script instead of a service worker)
import { cpSync, mkdirSync, readFileSync, rmSync, writeFileSync } from 'node:fs';

const src = 'extension';
const manifest = JSON.parse(readFileSync(`${src}/manifest.json`, 'utf8'));

rmSync('dist', { recursive: true, force: true });
mkdirSync('dist', { recursive: true });

cpSync(src, 'dist/extension-chromium', { recursive: true });

cpSync(src, 'dist/extension-firefox', { recursive: true });
const ff = structuredClone(manifest);
ff.background = { scripts: ['background.js'] };
ff.browser_specific_settings = { gecko: { id: 'druto@druto.app', strict_min_version: '121.0' } };
writeFileSync('dist/extension-firefox/manifest.json', JSON.stringify(ff, null, 2));

console.log('Built dist/extension-chromium and dist/extension-firefox');
