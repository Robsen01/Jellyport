use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
};
use walkdir::WalkDir;

const AUDIO: &str = "669 3gp aa aac aax ac3 act adp adplug adx afc amf aif aifc aiff alac amr ape ast au awb dmf dsf dsm dsp dts dvf eac3 ec3 far flac gdm gsm gym hps imf it m15 m4a m4b mac med mka mmf mod mogg mp2 mp3 mpa mpc mpp mp+ msv nmf nsf nsv oga ogg okt opus ra rf64 rm s3m sfx shn sid stm ult uni vox wav wma wv xm xsp ymf";
const SIDECARS: &str = "jpg jpeg png webp gif bmp lrc elrc txt";
const PLAYLIST_LIMIT: u64 = 2 * 1024 * 1024;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Track {
    pub name: String,
    pub format: String,
    pub bytes: u64,
    #[serde(skip)]
    relative: PathBuf,
    #[serde(skip)]
    destination: PathBuf,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Preview {
    pub name: String,
    pub tracks: Vec<Track>,
    pub formats: BTreeMap<String, usize>,
    pub bytes: u64,
    pub skipped: usize,
    pub playlist: Option<String>,
    #[serde(skip)]
    root: PathBuf,
    #[serde(skip)]
    sidecars: Vec<PathBuf>,
    #[serde(skip)]
    order: Vec<PathBuf>,
}

fn extension(path: &Path) -> String {
    path.extension()
        .and_then(|part| part.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn label(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into()
}

// MP4 can contain audio, video, or both. Inspect handler tags with bounded box
// parsing, without decoding media or reading the payload into memory.
fn mp4_audio_only(path: &Path) -> io::Result<bool> {
    fn handlers(file: &mut File, start: u64, end: u64, depth: u8, bits: &mut u8) -> io::Result<()> {
        let mut position = start;
        while end.saturating_sub(position) >= 8 {
            file.seek(SeekFrom::Start(position))?;
            let mut header = [0; 8];
            file.read_exact(&mut header)?;
            let length = u32::from_be_bytes(header[..4].try_into().unwrap());
            let (size, header_size) = match length {
                0 => (end - position, 8),
                1 => {
                    let mut wide = [0; 8];
                    file.read_exact(&mut wide)?;
                    (u64::from_be_bytes(wide), 16)
                }
                n => (u64::from(n), 8),
            };
            if size < header_size || size > end - position {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "Invalid MP4 box",
                ));
            }
            let payload = position + header_size;
            let next = position + size;
            match (depth, &header[4..]) {
                (0, b"moov") | (1, b"trak") | (2, b"mdia") => {
                    handlers(file, payload, next, depth + 1, bits)?;
                }
                (3, b"hdlr") if next - payload >= 12 => {
                    file.seek(SeekFrom::Start(payload + 8))?;
                    let mut handler = [0; 4];
                    file.read_exact(&mut handler)?;
                    match &handler {
                        b"soun" => *bits |= 1,
                        b"vide" => *bits |= 2,
                        _ => {}
                    }
                }
                _ => {}
            }
            position = next;
        }
        Ok(())
    }

    let mut file = File::open(path)?;
    let len = file.metadata()?.len();
    let mut bits = 0;
    handlers(&mut file, 0, len, 0, &mut bits)?;
    Ok(bits == 1)
}

pub fn inspect(source: &Path) -> Result<Preview, String> {
    let source = source
        .canonicalize()
        .map_err(|e| format!("Open source folder: {e}"))?;
    let explicit = source.is_file();
    if explicit && !matches!(extension(&source).as_str(), "m3u" | "m3u8") {
        return Err("Choose a folder or an M3U/M3U8 playlist file.".into());
    }
    let root = if explicit {
        source.parent().ok_or("Playlist has no parent folder.")?
    } else {
        &source
    };
    let mut result = Preview {
        name: if explicit {
            source
                .file_stem()
                .unwrap_or_default()
                .to_string_lossy()
                .into()
        } else {
            label(root)
        },
        tracks: vec![],
        formats: BTreeMap::new(),
        bytes: 0,
        skipped: 0,
        playlist: None,
        root: root.into(),
        sidecars: vec![],
        order: vec![],
    };
    let mut playlists = Vec::new();

    for entry in WalkDir::new(root)
        .min_depth(1)
        .into_iter()
        .filter_entry(|entry| !entry.file_name().to_string_lossy().starts_with('.'))
    {
        let entry = entry.map_err(|e| format!("Read source folder: {e}"))?;
        let path = entry.path();
        if !entry.file_type().is_file() {
            if entry.path_is_symlink() {
                result.skipped += 1;
            }
            continue;
        }
        let relative = path.strip_prefix(root).unwrap().to_path_buf();
        let format = extension(path);
        if matches!(format.as_str(), "m3u" | "m3u8") {
            if relative.components().count() == 1 {
                playlists.push(path.to_path_buf());
            }
            continue;
        }
        if SIDECARS.split_whitespace().any(|value| value == format) {
            result.sidecars.push(relative);
            continue;
        }
        let mut destination = relative.clone();
        if format == "mp4" {
            if !mp4_audio_only(path).unwrap_or(false) {
                result.skipped += 1;
                continue;
            }
            destination.set_extension("m4a");
        } else if !AUDIO.split_whitespace().any(|value| value == format) {
            result.skipped += 1;
            continue;
        }
        let bytes = entry
            .metadata()
            .map_err(|e| format!("Read track size: {e}"))?
            .len();
        let name = relative
            .to_string_lossy()
            .replace(std::path::MAIN_SEPARATOR, "/");
        result.tracks.push(Track {
            name,
            format,
            bytes,
            relative,
            destination,
        });
    }

    result
        .tracks
        .sort_by(|a, b| natord::compare(&a.name, &b.name).then(a.name.cmp(&b.name)));
    let playlist = if explicit {
        Some(source.as_path())
    } else if playlists.len() == 1 {
        playlists.first().map(PathBuf::as_path)
    } else {
        None
    };
    if let Some(playlist) = playlist {
        let mut content = String::new();
        File::open(playlist)
            .and_then(|file| file.take(PLAYLIST_LIMIT + 1).read_to_string(&mut content))
            .map_err(|e| format!("Read playlist as UTF-8: {e}"))?;
        if content.len() as u64 > PLAYLIST_LIMIT {
            return Err("Playlist exceeds 2 MiB.".into());
        }
        let files: HashMap<_, _> = result
            .tracks
            .iter()
            .map(|track| (track.relative.clone(), track.destination.clone()))
            .collect();
        let mut used = HashSet::new();
        for line in content
            .trim_start_matches('\u{feff}')
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty() && !line.starts_with('#'))
        {
            let separators = line.replace('\\', "/");
            let path = Path::new(&separators);
            if separators.contains(':')
                || path
                    .components()
                    .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
            {
                return Err(format!(
                    "Playlist entries must be relative to the playlist folder: {line}"
                ));
            }
            let relative: PathBuf = path
                .components()
                .filter_map(|part| match part {
                    Component::Normal(name) => Some(name),
                    _ => None,
                })
                .collect();
            let dest = files
                .get(&relative)
                .ok_or_else(|| format!("Playlist track is missing or unsupported: {line}"))?;
            result.order.push(dest.clone());
            used.insert(relative);
        }
        if result.order.is_empty() {
            return Err("This playlist contains no tracks.".into());
        }
        result.playlist = Some(label(playlist));
        if explicit {
            result.tracks.retain(|track| used.contains(&track.relative));
            result
                .sidecars
                .retain(|sidecar| used.iter().any(|file| file.parent() == sidecar.parent()));
        }
    }

    if result.tracks.is_empty() {
        return Err(
            "No supported music files were found. MP4 files must contain audio only.".into(),
        );
    }
    let mut names = HashMap::new();
    for path in result
        .tracks
        .iter()
        .map(|track| &track.destination)
        .chain(&result.sidecars)
    {
        for part in path.components() {
            validate_name(
                part.as_os_str()
                    .to_str()
                    .ok_or("A filename is not valid Unicode.")?,
            )?;
        }
        for (index, ancestor) in path
            .ancestors()
            .filter(|item| !item.as_os_str().is_empty())
            .enumerate()
        {
            let key = ancestor.to_string_lossy().to_lowercase();
            let is_file = index == 0;
            if let Some((existing, existing_is_file)) = names.insert(key, (ancestor, is_file)) {
                if existing != ancestor || existing_is_file || is_file {
                    return Err(format!(
                        "These paths would collide at the destination: {} and {}",
                        existing.display(),
                        ancestor.display()
                    ));
                }
            }
        }
    }
    for track in &result.tracks {
        result.bytes += track.bytes;
        *result
            .formats
            .entry(track.format.to_uppercase())
            .or_insert(0) += 1;
    }
    Ok(result)
}

pub fn validate_name(name: &str) -> Result<(), String> {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    let device = matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
        || ["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                matches!(
                    suffix,
                    "0" | "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
                )
            })
        });
    if name.trim() != name
        || name.is_empty()
        || name.starts_with('.')
        || name.ends_with('.')
        || device
        || name
            .chars()
            .any(|ch| ch.is_control() || "<>:\"/\\|?*".contains(ch))
    {
        return Err(format!("Use a portable folder or file name: {name}"));
    }
    Ok(())
}

pub struct Copied {
    pub folder: PathBuf,
    pub tracks: Vec<PathBuf>,
    pub order: Vec<PathBuf>,
}

pub fn copy(
    preview: &Preview,
    root: &Path,
    name: &str,
    mut progress: impl FnMut(usize, u64),
) -> Result<Copied, String> {
    validate_name(name)?;
    if !root.is_absolute() {
        return Err("Choose an absolute path to the music folder.".into());
    }
    let root = root
        .canonicalize()
        .map_err(|e| format!("Open destination music folder: {e}"))?;
    if root.starts_with(&preview.root) {
        return Err(
            "The music destination is inside the source folder. Choose a separate folder.".into(),
        );
    }
    let folder = root.join(name);
    fs::create_dir(&folder).map_err(|e| {
        format!(
            "Create {}: {e}. Choose a new name if the folder already exists.",
            folder.display()
        )
    })?;
    let marker = folder.join(".ignore");
    let result = (|| {
        File::create(&marker)?;
        let mut completed = 0;
        for (index, track) in preview.tracks.iter().enumerate() {
            let bytes = copy_file(
                &preview.root,
                &track.relative,
                &folder.join(&track.destination),
            )?;
            if bytes != track.bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "A source file changed during import",
                ));
            }
            completed += bytes;
            progress(index + 1, completed);
        }
        for relative in &preview.sidecars {
            copy_file(&preview.root, relative, &folder.join(relative))?;
        }
        fs::remove_file(&marker)
    })();

    if let Err(error) = result {
        let cleanup = fs::remove_dir_all(&folder);
        return Err(match cleanup {
            Ok(()) => format!("Copy failed: {error}"),
            Err(cleanup) => format!(
                "Copy failed: {error}. Clean up {} before retrying: {cleanup}",
                folder.display()
            ),
        });
    }
    let tracks: Vec<_> = preview
        .tracks
        .iter()
        .map(|track| track.destination.clone())
        .collect();
    let order = if preview.order.is_empty() {
        tracks.clone()
    } else {
        preview.order.clone()
    };
    Ok(Copied {
        folder,
        tracks,
        order,
    })
}

fn copy_file(root: &Path, relative: &Path, destination: &Path) -> io::Result<u64> {
    let source = root.join(relative);
    if source.canonicalize()? != source || !fs::symlink_metadata(&source)?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Source path changed during import",
        ));
    }
    fs::create_dir_all(destination.parent().unwrap())?;
    let mut output = OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(destination)?;
    io::copy(&mut File::open(source)?, &mut output)
}
