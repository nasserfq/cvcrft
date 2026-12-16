# Seera iOS app

Expo (SDK 58) app for iPhone. It signs in with the website's email code and reuses the
website session cookie, so it talks to the same Rails and Rust endpoints as the browser.
Plan: `plans/2026-12-16-ios-app.md`.

## Run it on an iPhone

Every dependency ships in Expo Go, so no native build is needed.

```sh
cd mobile
npm install
npx expo start        # scan the QR code with the iPhone camera, it opens in Expo Go
```

A development build (`npx expo run:ios`, needs Xcode) gives the real app name and bundle id.

## Point it at a local server

The server comes from `extra.apiUrl` in `app.json` (`https://cvcrft.com`).
Override it without editing files:

```sh
EXPO_PUBLIC_API_URL=http://192.168.1.20:3000 npx expo start   # your Mac's LAN IP
EXPO_PUBLIC_API_URL=http://localhost:3000 npx expo start      # iOS simulator
```

Bind the server to the network (`bin/rails s -b 0.0.0.0`). `/api/me` and `/cv-analysis/:id.json`
come from the Rust front door, not Rails: run it in front of Rails (see `rust/README.md`),
or the app stops at "The server needs an update."

## Checks

```sh
npm run check    # tsc --noEmit + node --test src/parse.test.ts
npm run bundle   # expo export --platform ios
```
