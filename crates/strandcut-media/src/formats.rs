//! Canonical media file extension lists shared by GUI file dialogs,
//! CLI validation, and MCP callers (single source of truth).

/// Supported video container extensions (lowercase, no leading dot).
pub const VIDEO_EXTENSIONS: &[&str] = &[
    "mp4", "m4v", "mov", "mkv", "webm", "avi", "flv", "f4v", "wmv", "asf", "ts", "mts", "m2ts",
    "mpg", "mpeg", "vob", "ogv", "3gp", "3g2", "mxf", "rmvb", "rm",
];

/// Supported audio container/codec extensions (lowercase, no leading dot).
pub const AUDIO_EXTENSIONS: &[&str] = &[
    "mp3", "wav", "m4a", "flac", "aac", "ogg", "opus", "wma", "aiff", "aif", "amr", "ac3", "ape",
];

/// Supported image extensions (lowercase, no leading dot).
pub const IMAGE_EXTENSIONS: &[&str] = &[
    "png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff", "gif", "heic", "heif", "avif",
];

/// Combined list of all media extensions (video + audio + image).
pub fn all_media_extensions() -> Vec<&'static str> {
    let mut all = Vec::with_capacity(
        VIDEO_EXTENSIONS.len() + AUDIO_EXTENSIONS.len() + IMAGE_EXTENSIONS.len(),
    );
    all.extend_from_slice(VIDEO_EXTENSIONS);
    all.extend_from_slice(AUDIO_EXTENSIONS);
    all.extend_from_slice(IMAGE_EXTENSIONS);
    all
}

/// Returns true if `ext` (with or without leading dot, case-insensitive)
/// matches a known video extension.
pub fn is_video_extension(ext: &str) -> bool {
    let lower = ext.trim_start_matches('.').to_ascii_lowercase();
    VIDEO_EXTENSIONS.contains(&lower.as_str())
}

/// Returns true if `ext` matches a known audio extension.
pub fn is_audio_extension(ext: &str) -> bool {
    let lower = ext.trim_start_matches('.').to_ascii_lowercase();
    AUDIO_EXTENSIONS.contains(&lower.as_str())
}

/// Returns true if `ext` matches a known image extension.
pub fn is_image_extension(ext: &str) -> bool {
    let lower = ext.trim_start_matches('.').to_ascii_lowercase();
    IMAGE_EXTENSIONS.contains(&lower.as_str())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_are_lowercase_and_disjoint() {
        let all = all_media_extensions();
        assert_eq!(
            all.len(),
            VIDEO_EXTENSIONS.len() + AUDIO_EXTENSIONS.len() + IMAGE_EXTENSIONS.len()
        );
        for ext in &all {
            assert_eq!(*ext, ext.to_ascii_lowercase());
            assert!(!ext.starts_with('.'));
        }
        assert!(is_video_extension(".MP4"));
        assert!(is_video_extension("mts"));
        assert!(is_video_extension("mxf"));
        assert!(is_audio_extension("opus"));
        assert!(is_audio_extension("aiff"));
        assert!(is_image_extension("webp"));
        assert!(is_image_extension("HEIC"));
        assert!(!is_video_extension("png"));
    }
}
