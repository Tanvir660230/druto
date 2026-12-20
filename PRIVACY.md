# Druto privacy policy

Effective 20 December 2026. Covers the Druto Download Manager app for Windows and the Druto
browser extension for Chrome, Edge and Firefox.

**In short:** Druto has no accounts, no analytics, no ads and no tracking. Nothing you
download, and nothing about you, is sent to the people who make Druto.

## What the app connects to

The app only talks to:

- **The sites you download from.** It requests the files you ask for, with the cookies and
  referring page your browser used for that download, so downloads that need a login work.
- **GitHub, for updates.** If "Look for new versions of Druto by itself" is on (Settings ›
  General), Druto checks a small file on GitHub about once a day. The request carries no
  information about you or your downloads. You can turn it off.
- **GitHub, for video tools.** The first time you download from a video site, Druto fetches
  yt-dlp, FFmpeg and Deno from their official GitHub release pages and checks each against its
  published checksum.
- **Other people sharing a torrent.** When you download a torrent, your computer connects
  directly to other computers sharing it, as with any torrent program. They can see your IP
  address. Druto stops sharing a torrent when it finishes, unless you turn sharing on.
- **Your browser extension, on the same PC.** The app listens on `127.0.0.1` only, so other
  computers on your network cannot reach it, and it accepts requests only from browser
  extensions, so websites cannot add downloads.

## What the app keeps on your PC

All of this stays on your computer:

| What | Where | Why |
|---|---|---|
| Your download list: links, file names, folders, progress | `%APPDATA%\app.druto.downloader` | To show your downloads and continue unfinished ones |
| Cookies for unfinished downloads | Same file, encrypted with Windows (DPAPI) so only your Windows account can read them | To continue a download that needs a login |
| Settings | Same folder | To remember your choices |
| Logs | `%LOCALAPPDATA%\app.druto.downloader\logs` | To find problems. They record site names (such as `example.com`), never full links or cookies |
| Crash report | Same folder, `last-crash.txt` | Shown to you after a crash. It is sent only if you choose to copy it into a problem report |
| Video tools | `%LOCALAPPDATA%\app.druto.downloader\tools` | yt-dlp, FFmpeg and Deno |

Uninstalling Druto offers to delete this data. You can also delete the two folders yourself.

## What the extension does

The extension's single purpose is to hand your downloads to the Druto app. To do that it:

- **Sees downloads your browser starts** (the `downloads` permission), so it can pass them to
  Druto. If Druto cannot fetch a link itself, the browser finishes the download as usual.
- **Reads the cookies of the site a download comes from** (the `cookies` permission), and
  passes them to the Druto app with the link, so downloads that need a login work. Cookies are
  read for that one site, only when a download is handed over.
- **Notices video and audio files a page loads** (the `webRequest` permission and access to
  all sites), by reading response headers only, so it can list them in its menu and show a
  Download button on players. It does not read or change page content, and it ignores
  streaming services that lock their videos.
- **Adds "Download with Druto" to the right-click menu** (the `contextMenus` permission).
- **Remembers your extension settings** (the `storage` permission): whether to take over
  downloads, the smallest file size to take, and sites you chose to leave to the browser.

Everything the extension handles goes only to the Druto app on the same computer, over
`127.0.0.1`. The extension sends nothing to the makers of Druto or to anyone else, contains no
analytics, and loads no code from the internet.

## Children

Druto is a general-purpose tool and does not knowingly collect anything from anyone,
including children.

## Changes

If this policy changes, the new version will be published with the app's release notes and
at the same address as this page, with a new effective date.

## Contact

Questions about privacy: open an issue at https://github.com/Tanvir660230/druto/issues.
