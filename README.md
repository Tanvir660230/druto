# Druto Download Manager

A fast, light download manager for Windows. Free, no ads, no tracking.
English and বাংলা. [বাংলায় পড়ুন](README.bn.md)

**[Download for Windows 10 and 11](https://github.com/Tanvir660230/druto/releases/latest)** (about 6 MB)

## What it does

- **Faster downloads.** Each file is split into parts that download at the same time, over as
  many connections as the server allows (up to 32). When one part finishes, its connection
  takes over half of the biggest part left, so a slow connection never holds up the end.
- **Downloads that survive.** A dropped connection, a sleeping PC or a restart: Druto carries
  on where it stopped, and checks the file on the server has not changed. Failed downloads try
  again by themselves.
- **Expired links.** Many sites' download links stop working after a while. Give Druto a fresh
  link to the same file and it continues instead of starting over.
- **From your browser.** With the extension for Chrome, Edge or Firefox (Brave, Opera and
  Vivaldi use the Chrome one), downloads you start in the browser go to Druto. If Druto cannot
  fetch a link itself (a form, a one-time link), the browser finishes it as usual.
- **Videos and music.** Paste a link from YouTube, Facebook, TikTok, Instagram, X, Vimeo and
  about a thousand other sites, pick the quality, or keep just the sound as MP3 or M4A.
  Playlists go into one folder. Sites that lock their videos (DRM) are left alone.
- **Torrents.** Magnet links and .torrent files, with a file list to choose from. A torrent
  with many files gets its own folder, never mixing with files you already have.
- **Tidy.** Files are sorted into Video, Music, Programs, Documents and more. A queue, a daily
  schedule, a speed limit, and an option to shut down the PC when the queue is done.
- **Checked.** Paste a SHA-256 from the website and Druto confirms the file matches.
- **Updates itself**, after asking. Updates are signed; Druto installs only updates signed by
  its makers.

## Install

1. Download `Druto_1.0.0_x64-setup.exe` from the
   [latest release](https://github.com/Tanvir660230/druto/releases/latest) and run it. It
   installs for your Windows account only and needs no administrator rights.
2. Connect your browser: Settings › Browser › **Add to Edge** (or Chrome). Until the
   extension is in the stores, Druto opens the browser's extensions page and copies the
   extension's folder; there, turn on **Developer mode**, click **Load unpacked** and paste
   the folder with Ctrl + V. Druto shows the browser as **Connected** once it is in.
3. The first time you download from a video site, Druto fetches the tools it needs (yt-dlp,
   FFmpeg, Deno; about 160 MB, once) from their official pages and checks each one.

Until the installer is code-signed, Windows SmartScreen may say it "protected your PC". Choose
**More info**, then **Run anyway**. The installer and each update also carry a signature that
Druto checks before installing an update.

## Keyboard

| Keys | Action |
|---|---|
| Ctrl+V | Add the copied link |
| Ctrl+N | Add download |
| Space | Pause or resume the selected downloads |
| Delete / Shift+Delete | Delete from the list / with the files |
| Enter | Open a finished file |
| Shift+F10 or the Menu key | More actions for the selected downloads |
| Ctrl+A, Ctrl+F, Ctrl+, | Select all, search, settings |

## Privacy

No accounts, analytics or ads. Druto talks only to the sites you download from, to GitHub for
updates and video tools, and to its browser extension on the same PC (127.0.0.1 only). Full
policy: [PRIVACY.md](PRIVACY.md).

## Build it yourself

Needs Windows, [Rust](https://rustup.rs), Node.js 20+ and pnpm.

```
pnpm install
pnpm dev                       # run the app
pnpm ext                       # build the browser extension (dist/)
cd src-tauri && cargo test     # engine tests
```

A release build (`pnpm build`) also signs the update files, so it needs the
`TAURI_SIGNING_PRIVATE_KEY` and `TAURI_SIGNING_PRIVATE_KEY_PASSWORD` environment variables.
Releases are built by `.github/workflows/release.yml` when a `v*` tag is pushed.

The engine tests include a deliberately unreliable server (cuts every fifth answer and refuses
more than six connections; the file must still match byte for byte), a ramp-up test, 16
downloads racing for the same file name, and a check that saved cookies are always encrypted.

## Licences

Druto is open source under the [MIT licence](LICENSE).

Third-party software and licences: [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
