use jellyport::{
    files::{copy, inspect},
    jellyfin::{connect, MusicRoot},
};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::{Path, PathBuf},
    thread,
    time::Duration,
};
use uuid::Uuid;

struct Sandbox(PathBuf);

impl Sandbox {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("jellyport-test-{}", Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn folder(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        fs::create_dir(&path).unwrap();
        path
    }
}

impl Drop for Sandbox {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn playlist_copies_only_referenced_tracks_and_preserves_order() {
    let dir = Sandbox::new();
    let source = dir.folder("source");
    let destination = dir.folder("destination");
    fs::create_dir(source.join("CD 2")).unwrap();
    fs::write(source.join("CD 2/10.flac"), "flac").unwrap();
    fs::write(source.join("02.MP3"), "mp3").unwrap();
    fs::write(source.join("25.opus"), "unlisted").unwrap();
    fs::write(source.join("cover.jpg"), "art").unwrap();
    let playlist = source.join("Rotation.m3u8");
    fs::write(
        &playlist,
        "\u{feff}#EXTM3U\r\nCD 2\\10.flac\r\n02.MP3\r\nCD 2/10.flac\r\n",
    )
    .unwrap();

    let preview = inspect(&playlist).unwrap();
    let copied = copy(&preview, &destination, "Rotation", |_, _| {}).unwrap();
    assert_eq!(
        copied.order,
        ["CD 2/10.flac", "02.MP3", "CD 2/10.flac"].map(|name| name.split('/').collect::<PathBuf>())
    );
    assert_eq!(copied.tracks.len(), 2);
    assert_eq!(fs::read(copied.folder.join("02.MP3")).unwrap(), b"mp3");
    assert!(copied.folder.join("cover.jpg").exists());
    assert!(!copied.folder.join("25.opus").exists());
    assert!(!copied.folder.join(".ignore").exists());
    assert!(copy(&preview, &destination, "Rotation", |_, _| {}).is_err());
    assert_eq!(fs::read(copied.folder.join("02.MP3")).unwrap(), b"mp3");
}

#[test]
fn playlist_paths_cannot_escape_the_source() {
    let dir = Sandbox::new();
    let source = dir.folder("source");
    let playlist = source.join("outside.m3u");
    fs::write(dir.0.join("external.flac"), "music").unwrap();
    fs::write(&playlist, "../external.flac\n").unwrap();
    assert!(inspect(&playlist)
        .err()
        .unwrap()
        .contains("must be relative"));
}

fn mp4_box(kind: &[u8; 4], payload: &[u8]) -> Vec<u8> {
    let mut result = ((8 + payload.len()) as u32).to_be_bytes().to_vec();
    result.extend_from_slice(kind);
    result.extend_from_slice(payload);
    result
}

fn mp4_handler(kind: &[u8; 4]) -> Vec<u8> {
    let mut payload = vec![0; 8];
    payload.extend_from_slice(kind);
    mp4_box(b"trak", &mp4_box(b"mdia", &mp4_box(b"hdlr", &payload)))
}

#[test]
fn audio_only_mp4_is_imported_as_m4a_without_reencoding() {
    let dir = Sandbox::new();
    let source = dir.folder("source");
    let destination = dir.folder("destination");
    let audio_track = mp4_handler(b"soun");
    let audio_mp4 = mp4_box(b"moov", &audio_track);
    fs::write(source.join("audio.mp4"), &audio_mp4).unwrap();
    let video_mp4 = mp4_box(b"moov", &[audio_track, mp4_handler(b"vide")].concat());
    fs::write(source.join("video.mp4"), video_mp4).unwrap();

    let preview = inspect(&source).unwrap();
    assert_eq!(preview.skipped, 1);
    let copied = copy(&preview, &destination, "Album", |_, _| {}).unwrap();
    assert_eq!(
        fs::read(copied.folder.join("audio.m4a")).unwrap(),
        audio_mp4
    );
    assert!(!copied.folder.join("video.m4a").exists());
}

#[test]
fn jellyfin_uses_the_base_path_and_creates_a_private_ordered_playlist() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let server = format!("http://{}/jellyfin", listener.local_addr().unwrap());
    assert!(connect(&server, "Listener", "example".into(), false, "local-test").is_err());

    let mock = thread::spawn(move || {
        let exchanges = [
            (
                "POST /jellyfin/Users/AuthenticateByName",
                "200 OK",
                r#"{"AccessToken":"local-token","User":{"Id":"account","Name":"Listener","Policy":{"IsAdministrator":true}}}"#,
            ),
            (
                "POST /jellyfin/Library/Media/Updated",
                "403 Forbidden",
                "{}",
            ),
            (
                "GET /jellyfin/ScheduledTasks",
                "200 OK",
                r#"[{"Id":"a6eda117732b43e890900858dee41b75","Key":"RefreshLibrary"}]"#,
            ),
            (
                "POST /jellyfin/ScheduledTasks/Running/a6eda117732b43e890900858dee41b75",
                "204 No Content",
                "",
            ),
            (
                "GET /jellyfin/Items?",
                "200 OK",
                r#"{"Items":[{"Id":"id-b","Path":"D:\\Music\\Rotation\\02.mp3"}]}"#,
            ),
            (
                "GET /jellyfin/Items?",
                "200 OK",
                r#"{"Items":[{"Id":"id-a","Path":"D:\\Music\\Rotation\\01.flac"}]}"#,
            ),
            (
                "POST /jellyfin/Playlists",
                "200 OK",
                r#"{"Id":"a6eda117732b43e890900858dee41b75"}"#,
            ),
        ];
        for (index, (prefix, status, body)) in exchanges.into_iter().enumerate() {
            let (mut client, _) = listener.accept().unwrap();
            client
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut reader = BufReader::new(&mut client);
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            assert!(request.starts_with(prefix), "{request}");
            if matches!(index, 4 | 5) {
                assert!(request.contains(&format!("startIndex={}", index - 4)));
            }
            let mut length = 0;
            let mut token = false;
            loop {
                let mut line = String::new();
                if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = value.trim().parse().unwrap();
                }
                token |= line.starts_with("authorization: MediaBrowser ")
                    && line.contains("Token=\"local-token\"");
            }
            assert_eq!(token, index > 0);
            let mut payload = vec![0; length];
            reader.read_exact(&mut payload).unwrap();
            if prefix.ends_with("/Library/Media/Updated") {
                let notification: serde_json::Value = serde_json::from_slice(&payload).unwrap();
                assert_eq!(notification["Updates"][0]["Path"], r"D:\Music\Rotation");
            }
            if prefix.ends_with("/Playlists") {
                let playlist: serde_json::Value = serde_json::from_slice(&payload).unwrap();
                assert_eq!(playlist["Ids"], serde_json::json!(["id-a", "id-b", "id-a"]));
                assert_eq!(playlist["IsPublic"], false);
            }
            write!(client, "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });

    let session = connect(&server, "Listener", "example".into(), true, "local-test").unwrap();
    let root = MusicRoot::for_destination(Path::new("/Volumes/Music"), "D:/Music").unwrap();
    session
        .request_scan(&root.join("Rotation", Path::new("")))
        .unwrap();
    let paths = ["01.flac", "02.mp3"].map(|name| root.join("Rotation", Path::new(name)));
    let ids = session
        .wait_for_tracks(&paths, root.windows, |_| {})
        .unwrap();
    let order = [0, 1, 0]
        .map(|index| ids[&jellyport::jellyfin::path_key(&paths[index], root.windows)].as_str());
    assert_eq!(
        session.create_playlist("Rotation", &order, false).unwrap(),
        "a6eda117732b43e890900858dee41b75"
    );
    mock.join().unwrap();
}
