# Store listing: Druto browser extension

Everything needed to fill in the Chrome Web Store, Microsoft Edge Add-ons and Firefox Add-ons
forms. Upload the zip built for each store (`pnpm ext`, then `dist/druto-<store>-1.0.0.zip`).

| Store | Zip | YouTube | Notes |
|---|---|---|---|
| Chrome Web Store | `druto-chrome-1.0.0.zip` | Left out | One-time US$5 developer fee |
| Microsoft Edge Add-ons | `druto-edge-1.0.0.zip` | Left out | Free; Partner Center account |
| Firefox Add-ons (AMO) | `druto-firefox-1.0.0.zip` | Included | Free; reviewers may ask for the source build steps below |

The Chrome and Edge builds do not send YouTube pages to the app and show no Download button
on YouTube, because both stores reject extensions that download from YouTube. The app itself
still accepts YouTube links pasted into it.

## Name and summary

- **Name:** Druto Download Manager
- **Summary (132 characters max):** Sends your downloads, videos and magnet links to the Druto app on this PC, for faster downloads that resume.
- **Category:** Productivity (Chrome, Edge) / Download Management (Firefox)
- **Language:** English, with Bangla (বাংলা) included
- **Website:** https://github.com/Tanvir660230/druto
- **Support:** https://github.com/Tanvir660230/druto/issues
- **Privacy policy:** the published address of `website/privacy.html` (same text as `PRIVACY.md`)

## Description

> Druto is a free, open-source download manager for Windows. This extension connects your browser to the
> Druto app, so the files you download go to Druto instead of the browser.
>
> Why use it:
> • Faster: Druto downloads each file over many connections at once.
> • Downloads survive a dropped connection or a restart, and carry on where they stopped.
> • Expired download links can be swapped for a fresh one without starting over.
> • Video and audio files a page plays are listed in the extension's menu, with a Download
>   button on the player.
> • Magnet links open in Druto.
> • Right-click any link: "Download with Druto".
>
> Needs the Druto app for Windows (free): https://github.com/Tanvir660230/druto/releases/latest
> Without the app running, the browser downloads as usual.
>
> Private by design: the extension talks only to the Druto app on your own computer
> (127.0.0.1). No accounts, no analytics, nothing sent to us.
>
> Open source (MIT): https://github.com/Tanvir660230/druto
>
> Download only files you have the right to download.

## Single purpose (Chrome)

Hands the downloads, media files and magnet links the user starts in the browser to the Druto
download manager app installed on the same computer.

## Permission justifications

| Permission | Why it is needed |
|---|---|
| `downloads` | To see a download the browser starts, pause it while the Druto app checks it can fetch the same link, then cancel the browser's copy (if Druto took it) or resume it (if not). |
| `cookies` | Many downloads need the user's login on that site. The extension reads the cookies of the one site a download comes from and passes them to the Druto app with the link, so the app can fetch the file. Cookies go only to the app on the same computer. |
| `contextMenus` | Adds "Download with Druto" and "Download the video on this page with Druto" to the right-click menu. |
| `storage` | Remembers the user's extension settings (take over downloads on/off, smallest file size to take, sites left to the browser), and, in session memory, the media files found on open tabs. |
| `webRequest` | Reads response headers (content type and size) to notice video and audio files a page loads, so the extension can list them and show a Download button. It does not block or change any request. |
| Host access: all sites | Needed for `webRequest` and `cookies` to work on whichever site the user downloads from, for the Download button on video players on any site, and to reach the Druto app at `http://127.0.0.1`. |

**Remote code:** No. All code is in the package; nothing is loaded from the internet.

## Data handling answers

Chrome Web Store "Privacy practices" tab:

- **Data handled:** Authentication information (cookies of the site a download comes from) and
  web history (the address of a download and the page it came from). Both are passed only to
  the Druto app on the user's own computer, over 127.0.0.1, to perform the download.
- Tick all three certifications: not sold to third parties; not used or transferred for
  purposes unrelated to the single purpose; not used to determine creditworthiness or for lending.

Firefox: the manifest declares `data_collection_permissions: { required: ["none"] }`, because
nothing leaves the user's computer. Add this note for the reviewer:

> The extension sends download links, referring pages and that site's cookies to the Druto
> desktop app on the same computer (http://127.0.0.1, ports 47913 to 47922). Nothing is sent to
> the developer or any other server.

## Source build steps (for Firefox reviewers)

The full source is public at https://github.com/Tanvir660230/druto (MIT licence).
The extension is plain JavaScript with no bundler or minifier. `scripts/build-ext.mjs` copies
the `extension` folder, writes `config.js` for the store and, for Firefox, swaps the service
worker for a background script. To rebuild: install Node.js 20 or later, then run
`node scripts/build-ext.mjs` in the repository root; the result is `dist/extension-firefox`.

## Images to prepare

| Store | Image | Size |
|---|---|---|
| All | Icon | 128 × 128 (`extension/icons/icon-128.png`) |
| Chrome, Edge | Screenshots, 1 to 5 | 1280 × 800 |
| Chrome | Small promo tile | 440 × 280 |
| Edge | Small promo tile (optional) | 440 × 280 |
| Firefox | Screenshots | Any size, 1280 × 800 works |

Screenshot ideas: the app's download list with a few downloads running; the extension menu on
a page with a video; the Download button over a video player (not on YouTube, for Chrome and
Edge); the Add download window with quality choices; the app in Bangla.
