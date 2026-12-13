# SkyStash

A desktop cloud drive that keeps your files in your own Telegram account.
No bot: you sign in with your phone number and the code Telegram sends you.

## Features

- **Your storage, your account** — files live in a private Telegram channel you own.
- **Google-Drive-style interface** — folders, upload, download, rename, delete.
- **Large files** — files over 2 GB are split into parts and rejoined on download.
- **Encrypted vault** — your Telegram session and keys are encrypted with a password you set (AES-256-GCM, scrypt).
- **Upload / download speed tracker.**
- **Owner-only settings** — the API key editor is gated to the owner's device.
- **Central key switch** — the app can read its Telegram API key from one online file, so the key can be rotated for every copy at once.

## Run it

```
npm install
npm start
```

Build a Windows installer with `npm run dist`.

## One-time developer setup

Telegram requires every app that signs users in directly to have its own API
keys. Create a pair at https://my.telegram.org ("API development tools") and
put them in `src/config.js`. Your users then only see the phone-number screen.
If the file is left empty, the app asks for the keys on first run instead.

## How it works

- **Sign-in**: phone number, login code, and the Telegram two-step password if
  the account has one.
- **Storage**: a private channel called "SkyStash Storage" is created in the
  user's account. Each file is a document message there with a small JSON
  caption (`{"td":1,"p":"/folder","n":"name"}`); folders are text messages
  (`{"td":1,"d":"/folder"}`). The channel is the whole database, so signing in
  on another device shows the same drive.
- **App password**: the Telegram session and keys are stored in `vault.json`
  in the app's data folder, encrypted with AES-256-GCM using a key derived
  from the password (scrypt). "Forgot password" wipes the device only; the
  files stay in Telegram.
- **Limits**: Telegram allows files up to 2 GB (4 GB with Premium). Files are
  not encrypted before upload: they are as private as the user's Telegram
  account.

## Layout

- `src/main.js` window and IPC
- `src/tg.js` Telegram sign-in, storage channel, uploads and downloads
- `src/vault.js` password vault
- `src/ui/` the interface

## Credits

Created and maintained by [pxtoo66-source](https://github.com/pxtoo66-source),
with development help from Claude (Anthropic). Contributions welcome.

## License

Unlicensed / all rights reserved by the project owner.
