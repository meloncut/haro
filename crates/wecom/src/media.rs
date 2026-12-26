use anyhow::{anyhow, bail, Result};
use std::path::{Component, Path, PathBuf};

/// 企业微信长连接图片素材单张体积上限（10 MiB）
pub const MAX_IMAGE_BYTES: usize = 10 * 1024 * 1024;
/// 合法图片最小字节数（至少能容纳文件头魔数与基础信息）
pub const MIN_IMAGE_BYTES: usize = 12;
/// 企微长连接分片上传单片上限（Base64 编码前 512 KiB）
pub const UPLOAD_CHUNK_BYTES: usize = 512 * 1024;
/// 企微长连接单次分片上传最大分片数
pub const MAX_UPLOAD_CHUNKS: usize = 100;
/// 企微 `aibot_upload_media_init` 文件名字节上限
pub const MAX_FILENAME_BYTES: usize = 256;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageFormat {
    Png,
    Jpeg,
    Gif,
    Webp,
}

impl ImageFormat {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::Gif => "gif",
            Self::Webp => "webp",
        }
    }

    pub fn mime_type(&self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
        }
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.trim().to_ascii_lowercase().as_str() {
            "png" => Some(Self::Png),
            "jpg" | "jpeg" => Some(Self::Jpeg),
            "gif" => Some(Self::Gif),
            "webp" => Some(Self::Webp),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct ValidatedImage {
    pub canonical_path: PathBuf,
    pub filename: String,
    pub format: ImageFormat,
    pub mime_type: &'static str,
    pub size_bytes: usize,
    pub md5_hex: String,
    pub bytes: Vec<u8>,
}

/// 根据文件头魔数识别真实图片格式（不信任扩展名）。
pub fn detect_image_format(bytes: &[u8]) -> Option<ImageFormat> {
    if bytes.len() >= 24
        && bytes.starts_with(b"\x89PNG\r\n\x1a\n")
        && &bytes[12..16] == b"IHDR"
    {
        return Some(ImageFormat::Png);
    }
    if bytes.len() >= 12 && bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        return Some(ImageFormat::Jpeg);
    }
    if bytes.len() >= 14 && (bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a")) {
        return Some(ImageFormat::Gif);
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        return Some(ImageFormat::Webp);
    }
    None
}

/// 校验本地图片路径安全性、扩展名与魔数，并读取图片内容与 MD5。
pub fn validate_image_path_and_load(
    raw_path: &str,
    extra_blocked_roots: &[PathBuf],
) -> Result<ValidatedImage> {
    let trimmed = raw_path.trim();
    if trimmed.is_empty() {
        bail!("400:image_path 不能为空");
    }

    let path = Path::new(trimmed);
    if !path.is_absolute() {
        bail!("400:image_path 必须是本机绝对路径");
    }
    if path
        .components()
        .any(|c| matches!(c, Component::ParentDir))
    {
        bail!("403:路径中不允许包含上级目录跳转（..）");
    }

    if is_sensitive_path(path, extra_blocked_roots) {
        bail!("403:出于安全策略，禁止读取系统敏感目录或密钥目录中的文件");
    }

    let ext_format = path
        .extension()
        .and_then(|s| s.to_str())
        .and_then(ImageFormat::from_extension)
        .ok_or_else(|| {
            anyhow!("400:仅支持发送 PNG / JPG / GIF / WebP 格式图片文件")
        })?;

    if std::fs::symlink_metadata(path).is_err() {
        bail!("400:图片文件不存在或无法读取: {trimmed}");
    }

    let canonical = std::fs::canonicalize(path)
        .map_err(|e| anyhow!("400:无法解析图片路径（{trimmed}）: {e}"))?;

    if is_sensitive_path(&canonical, extra_blocked_roots) {
        bail!("403:出于安全策略，禁止读取系统敏感目录或密钥目录中的文件");
    }

    let canonical_ext_format = canonical
        .extension()
        .and_then(|s| s.to_str())
        .and_then(ImageFormat::from_extension)
        .ok_or_else(|| anyhow!("403:真实目标文件扩展名不是受支持的图片格式"))?;
    if canonical_ext_format != ext_format {
        bail!("403:符号链接目标文件扩展名与入口路径不一致，已拦截");
    }

    let meta = std::fs::metadata(&canonical)
        .map_err(|e| anyhow!("400:无法读取图片文件属性: {e}"))?;
    if !meta.is_file() {
        bail!("400:目标路径不是常规文件");
    }

    let declared_len = meta.len();
    if declared_len < MIN_IMAGE_BYTES as u64 {
        bail!("400:图片文件过小或为空（至少需要 {MIN_IMAGE_BYTES} 字节）");
    }
    if declared_len > MAX_IMAGE_BYTES as u64 {
        bail!(
            "400:图片大小超过企业微信 10MB 上限（当前 {:.2} MB）",
            declared_len as f64 / (1024.0 * 1024.0)
        );
    }

    let bytes = std::fs::read(&canonical)
        .map_err(|e| anyhow!("400:读取图片文件内容失败: {e}"))?;
    if bytes.len() < MIN_IMAGE_BYTES || bytes.len() > MAX_IMAGE_BYTES {
        bail!("400:图片字节大小超出允许范围（12B ~ 10MB）");
    }

    let detected = detect_image_format(&bytes).ok_or_else(|| {
        anyhow!("400:文件内容不是合法的 PNG / JPG / GIF / WebP 图片（魔数校验未通过）")
    })?;
    if detected != ext_format {
        bail!(
            "400:文件扩展名（{}）与实际图片内容格式（{}）不一致，请修正后重试",
            ext_format.as_str(),
            detected.as_str()
        );
    }

    let filename = sanitize_upload_filename(&canonical, detected);
    let md5 = md5_hex(&bytes);
    let size_bytes = bytes.len();

    Ok(ValidatedImage {
        canonical_path: canonical,
        filename,
        format: detected,
        mime_type: detected.mime_type(),
        size_bytes,
        md5_hex: md5,
        bytes,
    })
}

fn sanitize_upload_filename(path: &Path, format: ImageFormat) -> String {
    let raw_name = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("image");
    let cleaned: String = raw_name
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '/' | '\\' | '\0') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let suffix = format!(".{}", format.as_str());
    if cleaned.len() <= MAX_FILENAME_BYTES {
        return cleaned;
    }

    let stem = Path::new(&cleaned)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("image");
    let max_stem_bytes = MAX_FILENAME_BYTES.saturating_sub(suffix.len());
    let mut clipped = String::new();
    for ch in stem.chars() {
        if clipped.len() + ch.len_utf8() > max_stem_bytes {
            break;
        }
        clipped.push(ch);
    }
    if clipped.is_empty() {
        format!("image{suffix}")
    } else {
        format!("{clipped}{suffix}")
    }
}

fn is_sensitive_path(path: &Path, extra_blocked_roots: &[PathBuf]) -> bool {
    for comp in path.components() {
        if let Component::Normal(part) = comp {
            let s = part.to_string_lossy();
            if matches!(
                s.as_ref(),
                ".ssh" | ".gnupg" | ".git" | ".wecom-digital-employee-rs" | ".haro-vault.json"
            ) {
                return true;
            }
        }
    }

    if let Some(fname) = path.file_name().and_then(|s| s.to_str()) {
        let lower = fname.to_ascii_lowercase();
        if lower == ".env"
            || lower.starts_with(".env.")
            || matches!(
                lower.as_str(),
                ".netrc" | ".npmrc" | ".pypirc" | ".git-credentials" | ".claude.json"
            )
        {
            return true;
        }
    }

    for root in extra_blocked_roots {
        if path_starts_with_resolved(path, root) {
            return true;
        }
    }

    const SYSTEM_BLOCKED: &[&str] = &[
        "/etc",
        "/private/etc",
        "/System",
        "/bin",
        "/sbin",
        "/usr",
        "/dev",
        "/proc",
        "/var/db",
        "/var/root",
        "/var/log",
        "/var/backups",
        "/var/spool",
        "/private/var/db",
        "/private/var/root",
        "/private/var/log",
        "/private/var/backups",
        "/private/var/spool",
        "/Library/Keychains",
        "/Library/Application Support",
        "/Library/Preferences",
    ];
    for sys in SYSTEM_BLOCKED {
        if path_starts_with_resolved(path, Path::new(sys)) {
            return true;
        }
    }

    if let Some(home_path) = wecom_core::host_home_dir() {
        const HOME_BLOCKED: &[&str] = &[
            ".ssh",
            ".gnupg",
            ".aws",
            ".kube",
            ".docker",
            ".wecom-digital-employee-rs",
            ".gemini/config",
            ".gemini/antigravity/mcp_config.json",
            ".gemini/antigravity/implicit",
            ".gemini/antigravity/code_tracker",
            ".claude",
            ".codex",
            "Library/Keychains",
            "Library/Cookies",
            "Library/Application Support",
        ];
        for rel in HOME_BLOCKED {
            if path_starts_with_resolved(path, &home_path.join(rel)) {
                return true;
            }
        }
    }

    false
}

fn path_starts_with_resolved(candidate: &Path, root: &Path) -> bool {
    if candidate.starts_with(root) {
        return true;
    }
    if let Ok(canon_root) = std::fs::canonicalize(root)
        && candidate.starts_with(&canon_root)
    {
        return true;
    }
    false
}

/// 纯 Rust RFC 1321 MD5（用于企微 `aibot_upload_media_init` 的完整性校验字段）。
pub fn md5_hex(data: &[u8]) -> String {
    const S: [u32; 64] = [
        7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 7, 12, 17, 22, 5, 9, 14, 20, 5, 9, 14, 20, 5,
        9, 14, 20, 5, 9, 14, 20, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 4, 11, 16, 23, 6, 10,
        15, 21, 6, 10, 15, 21, 6, 10, 15, 21, 6, 10, 15, 21,
    ];
    const K: [u32; 64] = [
        0xd76aa478, 0xe8c7b756, 0x242070db, 0xc1bdceee, 0xf57c0faf, 0x4787c62a, 0xa8304613,
        0xfd469501, 0x698098d8, 0x8b44f7af, 0xffff5bb1, 0x895cd7be, 0x6b901122, 0xfd987193,
        0xa679438e, 0x49b40821, 0xf61e2562, 0xc040b340, 0x265e5a51, 0xe9b6c7aa, 0xd62f105d,
        0x02441453, 0xd8a1e681, 0xe7d3fbc8, 0x21e1cde6, 0xc33707d6, 0xf4d50d87, 0x455a14ed,
        0xa9e3e905, 0xfcefa3f8, 0x676f02d9, 0x8d2a4c8a, 0xfffa3942, 0x8771f681, 0x6d9d6122,
        0xfde5380c, 0xa4beea44, 0x4bdecfa9, 0xf6bb4b60, 0xbebfbc70, 0x289b7ec6, 0xeaa127fa,
        0xd4ef3085, 0x04881d05, 0xd9d4d039, 0xe6db99e5, 0x1fa27cf8, 0xc4ac5665, 0xf4292244,
        0x432aff97, 0xab9423a7, 0xfc93a039, 0x655b59c3, 0x8f0ccc92, 0xffeff47d, 0x85845dd1,
        0x6fa87e4f, 0xfe2ce6e0, 0xa3014314, 0x4e0811a1, 0xf7537e82, 0xbd3af235, 0x2ad7d2bb,
        0xeb86d391,
    ];

    let bit_len = (data.len() as u64).wrapping_mul(8);
    let mut padded = Vec::with_capacity(data.len() + 72);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_le_bytes());

    let mut a0: u32 = 0x67452301;
    let mut b0: u32 = 0xefcdab89;
    let mut c0: u32 = 0x98badcfe;
    let mut d0: u32 = 0x10325476;

    for chunk in padded.as_chunks::<64>().0 {
        let mut m = [0u32; 16];
        for (i, w) in m.iter_mut().enumerate() {
            let off = i * 4;
            *w = u32::from_le_bytes([chunk[off], chunk[off + 1], chunk[off + 2], chunk[off + 3]]);
        }

        let (mut a, mut b, mut c, mut d) = (a0, b0, c0, d0);
        for i in 0..64 {
            let (f, g) = match i {
                0..=15 => ((b & c) | ((!b) & d), i),
                16..=31 => ((d & b) | ((!d) & c), (5 * i + 1) % 16),
                32..=47 => (b ^ c ^ d, (3 * i + 5) % 16),
                _ => (c ^ (b | (!d)), (7 * i) % 16),
            };
            let temp = d;
            d = c;
            c = b;
            let sum = a.wrapping_add(f).wrapping_add(K[i]).wrapping_add(m[g]);
            b = b.wrapping_add(sum.rotate_left(S[i]));
            a = temp;
        }
        a0 = a0.wrapping_add(a);
        b0 = b0.wrapping_add(b);
        c0 = c0.wrapping_add(c);
        d0 = d0.wrapping_add(d);
    }

    let mut digest = [0u8; 16];
    digest[0..4].copy_from_slice(&a0.to_le_bytes());
    digest[4..8].copy_from_slice(&b0.to_le_bytes());
    digest[8..12].copy_from_slice(&c0.to_le_bytes());
    digest[12..16].copy_from_slice(&d0.to_le_bytes());

    let mut hex = String::with_capacity(32);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn temp_dir(label: &str) -> PathBuf {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let n = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "wecom-media-test-{label}-{}-{n}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    pub fn minimal_png() -> Vec<u8> {
        let mut bytes = Vec::new();
        bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&[0u8; 17]); // 13-byte IHDR + 4-byte CRC
        bytes
    }

    pub fn minimal_jpeg() -> Vec<u8> {
        vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F', 0x00, 0x01, 0xFF, 0xD9]
    }

    pub fn minimal_gif() -> Vec<u8> {
        b"GIF89a\x01\x00\x01\x00\x00\x00\x00;".to_vec()
    }

    pub fn minimal_webp() -> Vec<u8> {
        b"RIFF\x18\x00\x00\x00WEBPVP8 ".to_vec()
    }

    #[test]
    fn md5_matches_rfc1321_vectors() {
        assert_eq!(md5_hex(b""), "d41d8cd98f00b204e9800998ecf8427e");
        assert_eq!(md5_hex(b"a"), "0cc175b9c0f1b6a831c399e269772661");
        assert_eq!(md5_hex(b"abc"), "900150983cd24fb0d6963f7d28e17f72");
        assert_eq!(
            md5_hex(b"message digest"),
            "f96b697d7cb7938d525a2f31aaf161d0"
        );
        assert_eq!(
            md5_hex(b"abcdefghijklmnopqrstuvwxyz"),
            "c3fcd3d76192e4007dfb496cca67e13b"
        );
        assert_eq!(
            md5_hex(b"12345678901234567890123456789012345678901234567890123456789012345678901234567890"),
            "57edf4a22be3c955ac49da2e2107b67a"
        );
    }

    #[test]
    fn accepts_valid_png_jpg_gif_webp_and_rejects_mismatches() {
        let dir = temp_dir("formats");
        let png = dir.join("icon.png");
        let jpg = dir.join("photo.JPEG");
        let gif = dir.join("anim.gif");
        let webp = dir.join("sticker.webp");
        let spoofed = dir.join("fake.png");
        let wrong_ext = dir.join("actually_png.jpg");

        std::fs::write(&png, minimal_png()).unwrap();
        std::fs::write(&jpg, minimal_jpeg()).unwrap();
        std::fs::write(&gif, minimal_gif()).unwrap();
        std::fs::write(&webp, minimal_webp()).unwrap();
        std::fs::write(&spoofed, b"hello this is plain text not png").unwrap();
        std::fs::write(&wrong_ext, minimal_png()).unwrap();

        let p = validate_image_path_and_load(png.to_str().unwrap(), &[]).unwrap();
        assert_eq!(p.format, ImageFormat::Png);
        assert_eq!(p.mime_type, "image/png");
        assert_eq!(p.md5_hex, md5_hex(&minimal_png()));

        let j = validate_image_path_and_load(jpg.to_str().unwrap(), &[]).unwrap();
        assert_eq!(j.format, ImageFormat::Jpeg);

        let g = validate_image_path_and_load(gif.to_str().unwrap(), &[]).unwrap();
        assert_eq!(g.format, ImageFormat::Gif);

        let w = validate_image_path_and_load(webp.to_str().unwrap(), &[]).unwrap();
        assert_eq!(w.format, ImageFormat::Webp);

        assert!(validate_image_path_and_load(spoofed.to_str().unwrap(), &[]).is_err());
        assert!(validate_image_path_and_load(wrong_ext.to_str().unwrap(), &[]).is_err());

        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn blocks_traversal_sensitive_paths_symlinks_and_oversize() {
        let dir = temp_dir("security");
        let secret_dir = dir.join("secret_root");
        std::fs::create_dir_all(&secret_dir).unwrap();
        let secret_png = secret_dir.join("hidden.png");
        std::fs::write(&secret_png, minimal_png()).unwrap();

        let ok_png = dir.join("ok.png");
        std::fs::write(&ok_png, minimal_png()).unwrap();

        // 1. 相对路径与 .. 路径穿越拦截
        assert!(validate_image_path_and_load("relative/ok.png", &[]).is_err());
        let traversal = format!("{}/../{}/ok.png", dir.display(), dir.file_name().unwrap().to_string_lossy());
        assert!(validate_image_path_and_load(&traversal, &[]).is_err());

        // 2. 系统敏感目录拦截
        assert!(validate_image_path_and_load("/etc/passwd.png", &[]).is_err());
        assert!(validate_image_path_and_load("/System/Library/fake.png", &[]).is_err());

        // 3. 额外受保护目录 & 指向受保护目录的符号链接拦截
        assert!(validate_image_path_and_load(secret_png.to_str().unwrap(), std::slice::from_ref(&secret_dir)).is_err());

        #[cfg(unix)]
        {
            let link_to_secret = dir.join("alias.png");
            std::os::unix::fs::symlink(&secret_png, &link_to_secret).unwrap();
            assert!(
                validate_image_path_and_load(link_to_secret.to_str().unwrap(), std::slice::from_ref(&secret_dir))
                    .is_err()
            );
        }

        // 4. 体积过小与超过 10MB 拦截
        let tiny = dir.join("tiny.png");
        std::fs::write(&tiny, b"\x89PNG").unwrap();
        assert!(validate_image_path_and_load(tiny.to_str().unwrap(), &[]).is_err());

        let huge = dir.join("huge.png");
        let mut big = minimal_png();
        big.resize(MAX_IMAGE_BYTES + 1, 0);
        std::fs::write(&huge, big).unwrap();
        assert!(validate_image_path_and_load(huge.to_str().unwrap(), &[]).is_err());

        // 5. 超长文件名自动安全截断至 <= 256 字节并保留扩展名
        let long_stem = "哈".repeat(120);
        let long_name_path = dir.join(format!("{long_stem}.png"));
        std::fs::write(&long_name_path, minimal_png()).unwrap();
        let validated = validate_image_path_and_load(long_name_path.to_str().unwrap(), &[]).unwrap();
        assert!(validated.filename.len() <= MAX_FILENAME_BYTES);
        assert!(validated.filename.ends_with(".png"));

        let _ = std::fs::remove_dir_all(dir);
    }
}
