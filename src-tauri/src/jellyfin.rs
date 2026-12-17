use reqwest::{
    blocking::{Client, RequestBuilder, Response},
    header::HeaderValue,
    Method, Url,
};
use serde::Deserialize;
use serde_json::json;
use std::{
    collections::{HashMap, HashSet},
    path::Path,
    thread,
    time::{Duration, Instant},
};
use zeroize::Zeroizing;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub struct Session {
    base: Url,
    http: Client,
    authorization: HeaderValue,
    pub user: User,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct User {
    pub id: String,
    pub name: String,
    policy: Policy,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Policy {
    #[serde(default)]
    is_administrator: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct LoginResult {
    access_token: String,
    user: User,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct ItemPage {
    items: Vec<Item>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Item {
    id: String,
    path: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Task {
    id: String,
    key: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
struct CreatedPlaylist {
    id: String,
}

pub fn connect(
    server: &str,
    username: &str,
    password: String,
    allow_http: bool,
    device_id: &str,
) -> Result<Session, String> {
    let password = Zeroizing::new(password);
    let mut base = Url::parse(server.trim())
        .map_err(|_| "Enter a full Jellyfin URL, such as https://jellyfin.home.")?;
    if !matches!(base.scheme(), "https" | "http")
        || base.host().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return Err(
            "Use an HTTP(S) server URL without embedded credentials, query, or fragment.".into(),
        );
    }
    if base.scheme() == "http" && !allow_http {
        return Err("Use HTTPS, or explicitly enable HTTP for your trusted home network.".into());
    }
    if !base.path().ends_with('/') {
        base.path_segments_mut()
            .map_err(|_| "Invalid Jellyfin URL.")?
            .push("");
    }
    let http = Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(|_| "Could not initialize the secure HTTP client.")?;
    let authorization = format!("MediaBrowser Client=\"Jellyport\", Device=\"Jellyport Desktop\", DeviceId=\"{device_id}\", Version=\"{APP_VERSION}\"");
    let login: LoginResult = send(
        http.post(base.join("Users/AuthenticateByName").unwrap())
            .header("Authorization", &authorization)
            .json(&json!({"Username": username, "Pw": password.as_str()})),
        "Sign in",
    )?
    .json()
    .map_err(|_| "Jellyfin returned an invalid sign-in response.")?;
    let token = Zeroizing::new(login.access_token);
    if token.is_empty()
        || !token
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    {
        return Err("Jellyfin returned an invalid access token.".into());
    }
    let value = Zeroizing::new(format!("{authorization}, Token=\"{}\"", token.as_str()));
    let mut authorization =
        HeaderValue::from_str(value.as_str()).map_err(|_| "Invalid session header.")?;
    authorization.set_sensitive(true);
    Ok(Session {
        base,
        http,
        authorization,
        user: login.user,
    })
}

fn send(request: RequestBuilder, action: &str) -> Result<Response, String> {
    let response = request.send().map_err(|error| {
        let detail = if error.is_timeout() {
            "Jellyfin took too long to respond"
        } else {
            "could not reach Jellyfin or verify its TLS certificate"
        };
        format!("{action}: {detail}.")
    })?;
    match response.status().as_u16() {
        200..=299 => Ok(response),
        301..=399 => Err(format!(
            "{action}: use the final Jellyfin URL. The server returned a redirect."
        )),
        401 | 403 => Err(format!(
            "{action}: Jellyfin denied access. Check your credentials and library permissions."
        )),
        status => Err(format!("{action}: Jellyfin returned HTTP {status}.")),
    }
}

impl Session {
    pub fn identity(&self) -> (&Url, &str) {
        (&self.base, &self.user.id)
    }

    fn request(&self, method: Method, endpoint: &str) -> RequestBuilder {
        self.http
            .request(method, self.base.join(endpoint).unwrap())
            .header("Authorization", self.authorization.clone())
    }

    pub fn logout(self) {
        let _ = self.request(Method::POST, "Sessions/Logout").send();
    }

    pub fn request_scan(&self, path: &str) {
        let _ = self
            .request(Method::POST, "Library/Media/Updated")
            .json(&json!({"Updates": [{"Path": path, "UpdateType": "Created"}]}))
            .send();

        if self.user.policy.is_administrator {
            let tasks = send(
                self.request(Method::GET, "ScheduledTasks"),
                "Read scan task",
            )
            .and_then(|response| {
                response
                    .json::<Vec<Task>>()
                    .map_err(|_| "Invalid scan task list.".into())
            });
            if let Ok(tasks) = tasks {
                if let Some(task) = tasks.into_iter().find(|task| {
                    task.key == "RefreshLibrary" && uuid::Uuid::parse_str(&task.id).is_ok()
                }) {
                    let _ = self
                        .request(Method::POST, &format!("ScheduledTasks/Running/{}", task.id))
                        .send();
                }
            }
        }
    }

    pub fn wait_for_tracks(
        &self,
        paths: &[String],
        windows_paths: bool,
        mut progress: impl FnMut(usize),
    ) -> Result<HashMap<String, String>, String> {
        let wanted: HashSet<_> = paths
            .iter()
            .map(|path| path_key(path, windows_paths))
            .collect();
        let deadline = Instant::now() + Duration::from_secs(100);
        loop {
            let mut found = HashMap::new();
            let mut offset = 0;
            loop {
                let page: ItemPage = send(
                    self.request(Method::GET, "Items").query(&[
                        ("userId", self.user.id.as_str()),
                        ("recursive", "true"),
                        ("includeItemTypes", "Audio"),
                        ("fields", "Path"),
                        ("enableImages", "false"),
                        ("enableUserData", "false"),
                        ("enableTotalRecordCount", "false"),
                        ("sortBy", "DateCreated,SortName"),
                        ("sortOrder", "Descending"),
                        ("limit", "500"),
                        ("startIndex", &offset.to_string()),
                    ]),
                    "Read indexed tracks",
                )?
                .json()
                .map_err(|_| "Jellyfin returned an invalid track list.")?;
                let count = page.items.len();
                for item in page.items {
                    if let Some(path) = item.path {
                        let key = path_key(&path, windows_paths);
                        if wanted.contains(&key) {
                            found.insert(key, item.id);
                        }
                    }
                }
                progress(found.len());
                if found.len() == wanted.len() {
                    return Ok(found);
                }
                if count < 500 || Instant::now() >= deadline {
                    break;
                }
                offset += count;
            }
            if Instant::now() >= deadline {
                return Err(format!("Jellyfin indexed {} of {} tracks. Check the server music path and library access, then check again.", found.len(), wanted.len()));
            }
            thread::sleep(Duration::from_secs(4));
        }
    }

    pub fn create_playlist(
        &self,
        name: &str,
        ids: &[&str],
        public: bool,
    ) -> Result<String, String> {
        let response: CreatedPlaylist = send(
            self.request(Method::POST, "Playlists").json(&json!({
                "Name": name,
                "Ids": ids,
                "UserId": self.user.id,
                "MediaType": "Audio",
                "IsPublic": public,
            })),
            "Create playlist",
        )?
        .json()
        .map_err(|_| "Jellyfin did not confirm the playlist ID.".to_owned())?;
        if uuid::Uuid::parse_str(&response.id).is_err() {
            return Err("Jellyfin returned an invalid playlist ID.".into());
        }
        Ok(response.id)
    }
}

pub struct MusicRoot {
    prefix: String,
    pub windows: bool,
}

impl MusicRoot {
    pub fn parse(path: &str) -> Result<Self, String> {
        let path = path.trim();
        let bytes = path.as_bytes();
        let drive = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'/' | b'\\');
        let windows = drive || path.starts_with("\\\\") || path.starts_with("//");
        if !windows && !path.starts_with('/') {
            return Err("Enter the absolute music folder path as Jellyfin sees it.".into());
        }
        let normalized = if windows {
            path.replace('\\', "/")
        } else {
            path.to_owned()
        };
        if windows && !drive {
            let segments: Vec<_> = normalized.trim_start_matches('/').split('/').collect();
            if segments.len() < 2 || segments[0].is_empty() || segments[1].is_empty() {
                return Err("A Windows share path needs both a server and a share name.".into());
            }
        }
        if normalized.split('/').any(|part| matches!(part, "." | ".."))
            || normalized.chars().any(char::is_control)
        {
            return Err(
                "Use a server path without relative segments or control characters.".into(),
            );
        }
        let mut prefix = normalized.trim_end_matches('/').to_owned();
        if windows {
            prefix = prefix.replace('/', "\\");
        }
        Ok(Self { prefix, windows })
    }

    pub fn join(&self, folder: &str, relative: &Path) -> String {
        let separator = if self.windows { "\\" } else { "/" };
        let mut result = format!("{}{separator}{folder}", self.prefix);
        for component in relative.components() {
            result.push_str(separator);
            result.push_str(&component.as_os_str().to_string_lossy());
        }
        result
    }
}

pub fn path_key(path: &str, windows: bool) -> String {
    if windows {
        path.replace('\\', "/").to_lowercase()
    } else {
        path.to_owned()
    }
}
