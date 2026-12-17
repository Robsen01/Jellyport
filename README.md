# Jellyport

Jellyport is a Rust and Tauri desktop app for importing music into an existing Jellyfin server. Drop a folder or playlist into its One Monokai dark interface, choose Album or Playlist, and start the import.

## Connect to your library

1. Set up a **Music** library in Jellyfin. Mount its storage on your computer with write access, or use the library folder directly if Jellyfin runs on the same machine.
2. Enter your Jellyfin URL and sign in with a user who can see that library. Jellyport verifies HTTPS certificates against your system trust store. HTTP requires an explicit opt-in per session and sends credentials over an unencrypted connection.
3. Under **Import to**, choose the music library folder or its writable mount. If Jellyfin sees the same folder at a different path, open **Jellyfin path mapping** and enter its server path. For example, macOS might use `/Volumes/Music` while Jellyfin in Docker sees `/media/music`.
4. Drop a folder or an M3U/M3U8 file. Select **Album** to copy it into the music library, or **Playlist** to also create a named Jellyfin playlist. Playlists are private by default.

Jellyport creates a new subfolder under the destination. It copies nested folders, tagged files, artwork, and lyrics. Jellyfin reads embedded album and track tags after the copy. The album folder name controls the destination directory. Put one album in each source folder for Jellyfin's album grouping. [Jellyfin music library guide](https://jellyfin.org/docs/general/server/media/music/)

Playlist imports use natural filename order, or the entry order from an explicitly selected M3U/M3U8 file or the sole playlist file at the top of a dropped folder. Playlist entries must be UTF-8 paths relative to their playlist folder. An explicitly selected playlist copies its referenced tracks. An embedded playlist determines the order and membership of the Jellyfin playlist while the containing folder's music is copied.

The importer handles FLAC, MP3, M4A, M4B, AAC, ALAC, WAV, AIFF, Ogg Vorbis, Opus, APE, WMA, WavPack, and many of Jellyfin's other local audio extensions. Audio-only MP4 is copied with an `.m4a` extension so Jellyfin can index it. MP4 with video is skipped. Media is copied without transcoding, and playback depends on Jellyfin and the client.

Jellyport notifies Jellyfin after copying and requests the Scan Media Library task when signed in as an administrator. If indexing takes longer, select **Check again** to look for the copied files. If the status shows the wrong server path, update **Jellyfin path mapping** before checking again. Retry state is tied to the open Jellyport session.

The app keeps the password out of its saved settings and holds the access token in memory. Destination paths, URL, username, and a device ID are saved locally. Import folders are reserved before writes so existing imports aren't overwritten. During the copy, a Jellyfin `.ignore` marker excludes the unfinished folder from scans.

## Build installers

Install a stable Rust toolchain, Node.js, and the platform prerequisites. On Windows, use the MSVC Rust toolchain, Visual Studio Build Tools with Desktop development with C++, and WebView2. On macOS, install the Xcode command line tools. [Tauri prerequisites](https://tauri.app/start/prerequisites/)

From the repository root, run the command for your platform.

**Windows x64**

```powershell
npx --yes @tauri-apps/cli@2.13.1 build --bundles nsis -- --locked
```

The installer is in `src-tauri/target/release/bundle/nsis/`.

**Universal macOS**

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
npx --yes @tauri-apps/cli@2.13.1 build --target universal-apple-darwin --bundles dmg -- --locked
```

The disk image is in `src-tauri/target/universal-apple-darwin/release/bundle/dmg/`.

The **Build installers** GitHub Actions workflow runs both native builds and publishes the installers as workflow artifacts. The default artifacts are unsigned. Public distribution on macOS requires Developer ID signing and notarization for a standard Gatekeeper installation experience. [Tauri macOS signing](https://tauri.app/distribute/sign/macos/)

Run the desktop app in development on either platform with `npx --yes @tauri-apps/cli@2.13.1 dev`. Run the core tests with `cargo test --locked --manifest-path src-tauri/Cargo.toml --no-default-features`.
