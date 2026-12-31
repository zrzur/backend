//! Previews of activities and ads (tag `previews`, proposal 0072): a picture,
//! or a short video that plays while a card is open. The video's sound is
//! taken out here, before anything is stored, so no card can ever be loud.
//!
//! The file is a stranger's, so ffmpeg runs as it does for `webm.rs`: no
//! shell, local files only, a time limit, two at once. The picture is made
//! anew, always as H.264 in MP4: what a stranger built to trip up a player
//! never reaches one, and every card's player gets the same kind of file.

use std::{path::Path, process::Stdio, time::Duration};

use tokio::{process::Command, sync::Semaphore, time::timeout};

use crate::webm::{is_webm, run_limited, WebmRefusal};

/// Largest upload when the config names none
pub const PREVIEW_SIZE_LIMIT: usize = 8_000_000;
/// Largest picture; a video may use the whole limit
pub const PICTURE_SIZE_LIMIT: usize = 6_000_000;
/// Smallest picture, as for a cover
const PICTURE: (usize, usize) = (1280, 720);
/// Longest video, with a little for the last frame
const MAX_SECONDS: f64 = 15.2;
const WIDTH: std::ops::RangeInclusive<u32> = 640..=1920;
const MAX_HEIGHT: u32 = 1920;
const CODECS: [&str; 4] = ["h264", "vp8", "vp9", "av1"];
/// Their decoders, by all names ffmpeg may choose; no other one is ever opened.
/// The sound is thrown away, but ffprobe opens its decoder and gives up on the
/// whole file where it may not: so the usual ones of these containers are here
const DECODERS: &str = "h264,vp8,libvpx,vp9,libvpx-vp9,av1,libdav1d,libaom-av1,aac,mp3float,mp3,opus,libopus,vorbis,libvorbis";
/// What a decoder may be told to make: also in the middle of a stream
const MAX_PIXELS: u32 = 1920 * 1920;
/// The largest single piece of memory; one picture has under 6 MB
const MAX_ALLOC_BYTES: u64 = 64 << 20;
const TIME_LIMIT: Duration = Duration::from_secs(20);
const MAKE_LIMIT: Duration = Duration::from_secs(60);

static TURNS: Semaphore = Semaphore::const_new(2);

/// Why a preview is refused: the word the client gets
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewRefusal {
    /// Neither MP4 nor WebM, another codec, or not readable
    Video,
    Duration,
    Resolution,
    /// Too many at once, or ffmpeg is not there: nothing is stored
    Later,
}

impl PreviewRefusal {
    pub fn code(self) -> &'static str {
        match self {
            Self::Video => "video",
            Self::Duration => "duration",
            Self::Resolution => "resolution",
            Self::Later => "video_slow",
        }
    }
}

/// The container by its first bytes; none: no video we take
pub fn container(bytes: &[u8]) -> Option<&'static str> {
    if is_webm(bytes) {
        Some("webm")
    } else if bytes.get(4..8) == Some(b"ftyp") && !matches!(bytes.get(8..12), Some(b"avif" | b"avis" | b"heic" | b"mif1" | b"M4A ")) {
        Some("mp4")
    } else {
        None
    }
}

pub fn picture_ok(mime_type: &str, width: usize, height: usize) -> bool {
    matches!(mime_type, "image/png" | "image/jpeg" | "image/webp") && width >= PICTURE.0 && height >= PICTURE.1
}

/// The codec, size and length, as `ffprobe` wrote them. A recording of a
/// browser does not say its length (`coming`): the copy does
fn judge(probe: &str, coming: bool) -> Result<(), PreviewRefusal> {
    let value = |name: &str| probe.lines().find_map(|line| line.trim().strip_prefix(name)?.strip_prefix('=')).unwrap_or_default();
    if !CODECS.contains(&value("codec_name")) {
        return Err(PreviewRefusal::Video);
    }
    let (Ok(width), Ok(height)) = (value("width").parse::<u32>(), value("height").parse::<u32>()) else {
        return Err(PreviewRefusal::Video);
    };
    if !WIDTH.contains(&width) || !(1..=MAX_HEIGHT).contains(&height) {
        return Err(PreviewRefusal::Resolution);
    }
    match value("duration").parse::<f64>() {
        Ok(seconds) if seconds > 0.0 && seconds <= MAX_SECONDS => Ok(()),
        Ok(seconds) if seconds > MAX_SECONDS => Err(PreviewRefusal::Duration),
        _ if coming && value("duration") == "N/A" => Ok(()),
        _ => Err(PreviewRefusal::Video),
    }
}

/// What both programs may do with a stranger's file: the containers and
/// codecs we take, from this disk, with little memory
fn reads() -> [String; 10] {
    let (alloc, pixels) = (MAX_ALLOC_BYTES.to_string(), MAX_PIXELS.to_string());
    ["-max_alloc", &alloc, "-protocol_whitelist", "file", "-format_whitelist", "matroska,webm,mov,mp4", "-codec_whitelist", DECODERS, "-max_pixels", &pixels]
        .map(String::from)
}

fn ffmpeg_args(input: &str, out: &str) -> Vec<String> {
    let before = ["-nostdin", "-hide_banner", "-loglevel", "error"].map(String::from);
    // `-reinit_filter 0`: the size of the first picture holds for all of it,
    // also if a stream says another one in the middle
    let then = [
        "-reinit_filter", "0", "-threads", "2", "-i", input,
        "-map", "0:v:0", "-an", "-sn", "-dn", "-map_metadata", "-1", "-map_chapters", "-1",
        "-t", "16", "-vf", "scale=trunc(min(iw\\,1920)/2)*2:trunc(min(ih\\,1920)/2)*2,setsar=1", "-fpsmax", "30", "-pix_fmt", "yuv420p",
        "-c:v", "libx264", "-preset", "veryfast", "-crf", "24", "-maxrate", "3500k", "-bufsize", "7000k", "-threads", "2",
        // the index first: it plays before all of it is there
        "-movflags", "+faststart", "-f", "mp4", "-y", out,
    ]
    .map(String::from);
    before.into_iter().chain(reads()).chain(then).collect()
}

async fn probe(path: &str) -> Result<String, PreviewRefusal> {
    let mut command = Command::new("ffprobe");
    command
        .args(["-v", "error"])
        .args(reads())
        .args(["-select_streams", "v:0", "-show_entries", "stream=codec_name,width,height:format=duration"])
        .args(["-of", "default=nw=1", path])
        .env_clear()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(search) = std::env::var_os("PATH") {
        command.env("PATH", search);
    }
    let child = command.spawn().map_err(|_| PreviewRefusal::Later)?;
    match timeout(TIME_LIMIT, child.wait_with_output()).await {
        Ok(Ok(output)) if output.status.success() => Ok(String::from_utf8_lossy(&output.stdout).into_owned()),
        Ok(_) => Err(PreviewRefusal::Video),
        Err(_) => Err(PreviewRefusal::Later),
    }
}

/// The video made anew as MP4, without sound, data and metadata, never longer
/// than allowed and at most 30 pictures a second.
/// What came out is looked at again: a file may lie about its length.
pub async fn silent(input: &Path) -> Result<Vec<u8>, PreviewRefusal> {
    let _turn = timeout(Duration::from_secs(5), TURNS.acquire())
        .await
        .map_err(|_| PreviewRefusal::Later)?
        .map_err(|_| PreviewRefusal::Later)?;
    let input = input.to_str().ok_or(PreviewRefusal::Later)?;
    judge(&probe(input).await?, true)?;
    let output = tempfile::NamedTempFile::new().map_err(|_| PreviewRefusal::Later)?;
    let out = output.path().to_str().ok_or(PreviewRefusal::Later)?;
    let args = ffmpeg_args(input, out);
    run_limited("ffmpeg", &args, MAKE_LIMIT).await.map_err(|refusal| match refusal {
        WebmRefusal::Unreadable => PreviewRefusal::Video,
        WebmRefusal::TooSlow | WebmRefusal::Unavailable => PreviewRefusal::Later,
    })?;
    judge(&probe(out).await?, false)?;
    tokio::fs::read(output.path()).await.map_err(|_| PreviewRefusal::Later)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_a_probe_says() {
        let of = |codec: &str, w: &str, h: &str, s: &str| judge(&format!("codec_name={codec}\nwidth={w}\nheight={h}\nduration={s}\n"), false);
        assert_eq!(of("h264", "1280", "720", "15.000000"), Ok(()));
        assert_eq!(of("hevc", "1280", "720", "5"), Err(PreviewRefusal::Video));
        assert_eq!(of("vp9", "320", "180", "5"), Err(PreviewRefusal::Resolution));
        assert_eq!(of("vp9", "3840", "2160", "5"), Err(PreviewRefusal::Resolution));
        assert_eq!(of("av1", "1280", "720", "15.5"), Err(PreviewRefusal::Duration));
        for odd in ["N/A", "", "0", "-1", "NaN"] {
            assert_eq!(of("av1", "1280", "720", odd), Err(PreviewRefusal::Video), "{odd}");
        }
        assert_eq!(judge("codec_name=vp8\nwidth=640\nheight=360\nduration=N/A", true), Ok(()));
        assert_eq!(judge("", true), Err(PreviewRefusal::Video));
    }

    #[test]
    fn what_a_file_is() {
        assert_eq!(container(b"\0\0\0\x20ftypisom...."), Some("mp4"));
        assert_eq!(container(b"\0\0\0\x20ftypavif...."), None);
        assert_eq!(container(b"\x89PNG\r\n\x1a\n"), None);
        assert_eq!(container(b""), None);
        assert!(picture_ok("image/png", 1280, 720) && !picture_ok("image/gif", 1280, 720) && !picture_ok("image/png", 1279, 720));
    }

    #[test]
    fn both_programs_read_a_strangers_file_with_limits() {
        let args = ffmpeg_args("/tmp/in", "/tmp/out");
        let input = args.iter().position(|arg| arg == "-i").unwrap();
        for name in ["-max_alloc", "-max_pixels", "-codec_whitelist", "-protocol_whitelist", "-format_whitelist", "-reinit_filter"] {
            assert!(args[..input].iter().any(|arg| arg == name), "{name} counts for what is read only before -i");
        }
        assert!(reads().iter().all(|word| args.contains(word)));
        assert!(CODECS.iter().all(|codec| DECODERS.split(',').any(|decoder| decoder == *codec)));
    }

    /// Made here with ffmpeg; says so where there is none
    #[tokio::test]
    async fn the_sound_is_gone_and_a_long_one_refused() {
        let dir = tempfile::tempdir().unwrap();
        let make = |name: &str, seconds: &str, size: &str, codec: &[&str]| {
            let path = dir.path().join(name);
            let size = format!("testsrc=size={size}:rate=10");
            let done = std::process::Command::new("ffmpeg")
                .args(["-v", "error", "-f", "lavfi", "-i", &size, "-f", "lavfi", "-i", "sine", "-t", seconds])
                .args(codec)
                .arg("-y")
                .arg(&path)
                .status();
            done.is_ok_and(|s| s.success()).then_some(path)
        };
        let webm = ["-c:v", "libvpx", "-deadline", "realtime", "-c:a", "libopus"];
        let Some(good) = make("a.webm", "2", "640x360", &webm) else {
            assert!(std::env::var("NEED_FFMPEG").is_err(), "ffmpeg is wanted here");
            eprintln!("SKIPPED: no ffmpeg here");
            return;
        };
        let sounds = |path: &Path| {
            let out = std::process::Command::new("ffprobe").args(["-v", "error", "-select_streams", "a", "-show_entries", "stream=index", "-of", "csv"]).arg(path).output().unwrap();
            String::from_utf8_lossy(&out.stdout).lines().count()
        };
        assert_eq!(sounds(&good), 1);
        let clean = dir.path().join("clean.mp4");
        std::fs::write(&clean, silent(&good).await.unwrap()).unwrap();
        assert_eq!(container(&std::fs::read(&clean).unwrap()), Some("mp4"));
        assert!(probe(clean.to_str().unwrap()).await.unwrap().contains("codec_name=h264"));
        assert_eq!(sounds(&clean), 0);
        assert!(judge(&probe(clean.to_str().unwrap()).await.unwrap(), false).is_ok());
        // each usual sound: ffprobe opens it too, and must be allowed to
        for (name, codec) in [
            ("vorbis.webm", ["-c:v", "libvpx", "-c:a", "libvorbis"]),
            ("aac.mp4", ["-c:v", "libx264", "-c:a", "aac"]),
            ("mp3.mp4", ["-c:v", "libx264", "-c:a", "libmp3lame"]),
        ] {
            let path = make(name, "1", "640x360", &codec).unwrap();
            assert!(silent(&path).await.is_ok(), "{name}");
        }
        let other = make("other.mp4", "1", "640x360", &["-c:v", "mpeg4", "-c:a", "aac"]).unwrap();
        assert_eq!(silent(&other).await, Err(PreviewRefusal::Video), "a picture codec we do not take");
        let long = make("b.webm", "17", "640x360", &webm).unwrap();
        assert_eq!(silent(&long).await, Err(PreviewRefusal::Duration));
        let small = make("c.webm", "1", "320x180", &webm).unwrap();
        assert_eq!(silent(&small).await, Err(PreviewRefusal::Resolution));
        // another size in the middle: a stream that a browser plays as it is
        let joined = |first: &str, second: &str| {
            let list = dir.path().join("list.txt");
            std::fs::write(&list, format!("file '{first}'\nfile '{second}'\n")).unwrap();
            let path = dir.path().join(format!("{first}-{second}"));
            let done = std::process::Command::new("ffmpeg").args(["-v", "error", "-f", "concat", "-safe", "0", "-i"]).arg(&list).args(["-c", "copy", "-y"]).arg(&path).status();
            assert!(done.unwrap().success());
            path
        };
        make("larger.webm", "2", "1280x720", &webm).unwrap();
        make("giant.webm", "2", "3840x2160", &webm).unwrap();
        for second in ["larger.webm", "giant.webm"] {
            let made = silent(&joined("a.webm", second)).await.unwrap_or_else(|error| panic!("{second}: {error:?}"));
            std::fs::write(&clean, made).unwrap();
            // every picture, not only what the file says about itself
            let out = std::process::Command::new("ffprobe").args(["-v", "error", "-select_streams", "v:0", "-show_entries", "frame=width,height", "-of", "csv=p=0"]).arg(&clean).output().unwrap();
            let sizes: std::collections::BTreeSet<String> = String::from_utf8_lossy(&out.stdout).lines().map(|line| line.trim_end_matches(',').to_owned()).collect();
            assert_eq!(sizes.into_iter().collect::<Vec<_>>(), ["640,360"], "{second}");
        }
        std::fs::write(&long, b"\0\0\0\x20ftypisom and nothing more").unwrap();
        assert_eq!(silent(&long).await, Err(PreviewRefusal::Video));
    }
}
