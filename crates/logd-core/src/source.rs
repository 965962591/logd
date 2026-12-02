//! 文件接入层：内存映射 + 编码探测 + 按行解码。
//!
//! 50GB 文件全程不进堆。`memmap2` 把整个文件映射进 64 位地址空间（128TB 够用），
//! 常驻内存由 OS page cache 管，进程 RSS 不随文件大小增长。
//!
//! 匹配跑在 mmap 字节上，关键字按映射的编码编译（见 [`crate::matcher::encode_pattern`]）。
//! 无 BOM 的 UTF-16LE 日志先流式转换为磁盘上的 UTF-8 映射，其余直接映射原文件。

use std::fs::{File, OpenOptions};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

#[cfg(windows)]
use std::os::windows::fs::OpenOptionsExt;

use anyhow::{bail, Context, Result};
use encoding_rs::{CoderResult, UTF_16LE};
use memchr::memchr_iter;
use memmap2::Mmap;

/// 支持可独立逐行解码的 ASCII 兼容编码。
///
/// 行索引靠扫 `b'\n'`，所以不能加入 UTF-16/UTF-32；ISO-2022-JP 的转义状态又可能
/// 跨行延续，也不适合当前按任意行随机读取的模型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Encoding {
    Utf8,
    /// GB18030 是 GBK/GB2312 的超集，国内平台日志用这个覆盖面最广。
    Gb18030,
    Gbk,
    Big5,
    ShiftJis,
    EucJp,
    EucKr,
    Windows1250,
    Windows1251,
    Windows1252,
    Windows1253,
    Windows1254,
    Windows1255,
    Windows1256,
    Windows1257,
    Windows1258,
    Windows874,
    Iso8859_2,
    Iso8859_3,
    Iso8859_4,
    Iso8859_5,
    Iso8859_6,
    Iso8859_7,
    Iso8859_8,
    Iso8859_8I,
    Iso8859_10,
    Iso8859_13,
    Iso8859_14,
    Iso8859_15,
    Iso8859_16,
    Koi8R,
    Koi8U,
    Ibm866,
    Macintosh,
    XMacCyrillic,
    XUserDefined,
}

impl Encoding {
    pub const ALL: [Self; 36] = [
        Self::Utf8,
        Self::Gb18030,
        Self::Gbk,
        Self::Big5,
        Self::ShiftJis,
        Self::EucJp,
        Self::EucKr,
        Self::Windows1250,
        Self::Windows1251,
        Self::Windows1252,
        Self::Windows1253,
        Self::Windows1254,
        Self::Windows1255,
        Self::Windows1256,
        Self::Windows1257,
        Self::Windows1258,
        Self::Windows874,
        Self::Iso8859_2,
        Self::Iso8859_3,
        Self::Iso8859_4,
        Self::Iso8859_5,
        Self::Iso8859_6,
        Self::Iso8859_7,
        Self::Iso8859_8,
        Self::Iso8859_8I,
        Self::Iso8859_10,
        Self::Iso8859_13,
        Self::Iso8859_14,
        Self::Iso8859_15,
        Self::Iso8859_16,
        Self::Koi8R,
        Self::Koi8U,
        Self::Ibm866,
        Self::Macintosh,
        Self::XMacCyrillic,
        Self::XUserDefined,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Encoding::Utf8 => "UTF-8",
            Encoding::Gb18030 => "GB18030",
            Encoding::Gbk => "GBK / GB2312",
            Encoding::Big5 => "Big5",
            Encoding::ShiftJis => "Shift_JIS",
            Encoding::EucJp => "EUC-JP",
            Encoding::EucKr => "EUC-KR",
            Encoding::Windows1250 => "Windows-1250",
            Encoding::Windows1251 => "Windows-1251",
            Encoding::Windows1252 => "Windows-1252 / ISO-8859-1",
            Encoding::Windows1253 => "Windows-1253",
            Encoding::Windows1254 => "Windows-1254 / ISO-8859-9",
            Encoding::Windows1255 => "Windows-1255",
            Encoding::Windows1256 => "Windows-1256",
            Encoding::Windows1257 => "Windows-1257",
            Encoding::Windows1258 => "Windows-1258",
            Encoding::Windows874 => "Windows-874 / ISO-8859-11",
            Encoding::Iso8859_2 => "ISO-8859-2",
            Encoding::Iso8859_3 => "ISO-8859-3",
            Encoding::Iso8859_4 => "ISO-8859-4",
            Encoding::Iso8859_5 => "ISO-8859-5",
            Encoding::Iso8859_6 => "ISO-8859-6",
            Encoding::Iso8859_7 => "ISO-8859-7",
            Encoding::Iso8859_8 => "ISO-8859-8",
            Encoding::Iso8859_8I => "ISO-8859-8-I",
            Encoding::Iso8859_10 => "ISO-8859-10",
            Encoding::Iso8859_13 => "ISO-8859-13",
            Encoding::Iso8859_14 => "ISO-8859-14",
            Encoding::Iso8859_15 => "ISO-8859-15",
            Encoding::Iso8859_16 => "ISO-8859-16",
            Encoding::Koi8R => "KOI8-R",
            Encoding::Koi8U => "KOI8-U",
            Encoding::Ibm866 => "IBM866",
            Encoding::Macintosh => "macintosh",
            Encoding::XMacCyrillic => "x-mac-cyrillic",
            Encoding::XUserDefined => "x-user-defined",
        }
    }

    /// Decode one independently-addressable log line with this encoding.
    /// Invalid byte sequences are replaced instead of failing the scan.
    pub fn decode_bytes(self, bytes: &[u8]) -> std::borrow::Cow<'_, str> {
        self.codec().decode_without_bom_handling(bytes).0
    }

    pub(crate) fn codec(self) -> &'static encoding_rs::Encoding {
        match self {
            Encoding::Utf8 => encoding_rs::UTF_8,
            Encoding::Gb18030 => encoding_rs::GB18030,
            Encoding::Gbk => encoding_rs::GBK,
            Encoding::Big5 => encoding_rs::BIG5,
            Encoding::ShiftJis => encoding_rs::SHIFT_JIS,
            Encoding::EucJp => encoding_rs::EUC_JP,
            Encoding::EucKr => encoding_rs::EUC_KR,
            Encoding::Windows1250 => encoding_rs::WINDOWS_1250,
            Encoding::Windows1251 => encoding_rs::WINDOWS_1251,
            Encoding::Windows1252 => encoding_rs::WINDOWS_1252,
            Encoding::Windows1253 => encoding_rs::WINDOWS_1253,
            Encoding::Windows1254 => encoding_rs::WINDOWS_1254,
            Encoding::Windows1255 => encoding_rs::WINDOWS_1255,
            Encoding::Windows1256 => encoding_rs::WINDOWS_1256,
            Encoding::Windows1257 => encoding_rs::WINDOWS_1257,
            Encoding::Windows1258 => encoding_rs::WINDOWS_1258,
            Encoding::Windows874 => encoding_rs::WINDOWS_874,
            Encoding::Iso8859_2 => encoding_rs::ISO_8859_2,
            Encoding::Iso8859_3 => encoding_rs::ISO_8859_3,
            Encoding::Iso8859_4 => encoding_rs::ISO_8859_4,
            Encoding::Iso8859_5 => encoding_rs::ISO_8859_5,
            Encoding::Iso8859_6 => encoding_rs::ISO_8859_6,
            Encoding::Iso8859_7 => encoding_rs::ISO_8859_7,
            Encoding::Iso8859_8 => encoding_rs::ISO_8859_8,
            Encoding::Iso8859_8I => encoding_rs::ISO_8859_8_I,
            Encoding::Iso8859_10 => encoding_rs::ISO_8859_10,
            Encoding::Iso8859_13 => encoding_rs::ISO_8859_13,
            Encoding::Iso8859_14 => encoding_rs::ISO_8859_14,
            Encoding::Iso8859_15 => encoding_rs::ISO_8859_15,
            Encoding::Iso8859_16 => encoding_rs::ISO_8859_16,
            Encoding::Koi8R => encoding_rs::KOI8_R,
            Encoding::Koi8U => encoding_rs::KOI8_U,
            Encoding::Ibm866 => encoding_rs::IBM866,
            Encoding::Macintosh => encoding_rs::MACINTOSH,
            Encoding::XMacCyrillic => encoding_rs::X_MAC_CYRILLIC,
            Encoding::XUserDefined => encoding_rs::X_USER_DEFINED,
        }
    }
}

enum Backing {
    Mapped(Mmap),
    Utf8Snapshot(Mmap),
    /// 空文件在 Windows 上没法 mmap。
    Empty,
    /// 测试用的内存缓冲，免得每个用例都要落盘。
    #[cfg(test)]
    Owned(Vec<u8>),
}

pub struct FileSource {
    path: PathBuf,
    backing: Backing,
    disk_len: u64,
    bom_len: usize,
    encoding: Encoding,
}

impl FileSource {
    /// Maps the file for indexing. BOM-less UTF-16LE logs with an ASCII header
    /// first stream into a temporary UTF-8 mapping with bounded working memory.
    /// Call from a background worker for interactive opens. I/O failures are
    /// returned to the caller and the temporary file is reclaimed on close.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let file = open_log_file(&path).with_context(|| format!("打不开 {}", path.display()))?;
        let len = file
            .metadata()
            .with_context(|| format!("读不到 {} 的元信息", path.display()))?
            .len();

        let backing = if len == 0 {
            Backing::Empty
        } else {
            // SAFETY: append-only writers are supported; the UI periodically
            // replaces this fixed-length snapshot. In-place truncation while
            // a mapped page is being read can still trigger SIGBUS/EXCEPTION.
            let mmap = unsafe { Mmap::map(&file) }
                .with_context(|| format!("映射 {} 失败", path.display()))?;
            Backing::Mapped(mmap)
        };

        let mut src = Self {
            path,
            backing,
            disk_len: len,
            bom_len: 0,
            encoding: Encoding::Utf8,
        };
        if looks_like_utf16le_log(src.data()) {
            let snapshot = map_utf16le_as_utf8(src.data())
                .with_context(|| format!("转换 {} 为 UTF-8 失败", src.path.display()))?;
            src.backing = Backing::Utf8Snapshot(snapshot);
            return Ok(src);
        }
        let (enc, bom) = detect_encoding(src.data())?;
        src.encoding = enc;
        src.bom_len = bom;
        Ok(src)
    }

    #[inline]
    pub fn data(&self) -> &[u8] {
        match &self.backing {
            Backing::Mapped(m) | Backing::Utf8Snapshot(m) => m,
            Backing::Empty => &[],
            #[cfg(test)]
            Backing::Owned(v) => v,
        }
    }

    /// 用内存里的字节造一个 `FileSource`，只给单测用。
    #[cfg(test)]
    pub fn from_bytes_for_test(bytes: Vec<u8>, encoding: Encoding) -> Self {
        let bom_len = if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
            3
        } else {
            0
        };
        Self {
            path: PathBuf::from("<memory>"),
            disk_len: bytes.len() as u64,
            backing: Backing::Owned(bytes),
            bom_len,
            encoding,
        }
    }

    #[inline]
    pub fn len(&self) -> u64 {
        self.data().len() as u64
    }

    #[inline]
    pub fn is_empty(&self) -> bool {
        self.data().is_empty()
    }

    /// Physical file length at open, for detecting appends. The index uses
    /// `len()` and offsets into `data()`, which can be transcoded.
    pub fn disk_len(&self) -> u64 {
        self.disk_len
    }

    /// A transcoded mapping has its own byte offsets, so disk-file index
    /// caches cannot be applied to it.
    pub fn is_transcoded(&self) -> bool {
        matches!(&self.backing, Backing::Utf8Snapshot(_))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Cheaply verify that this source still looks like an append-only
    /// continuation of an older mapping. Sampling both ends catches normal
    /// log rotation without rescanning a multi-gigabyte prefix.
    /// Transcoded offsets require a fresh index when a snapshot changes.
    pub fn preserves_prefix(&self, previous: &Self) -> bool {
        const SAMPLE_BYTES: usize = 64 * 1024;

        if self.is_transcoded() || previous.is_transcoded() || self.len() < previous.len() {
            return false;
        }
        let old = previous.data();
        let new = self.data();
        let head_len = old.len().min(SAMPLE_BYTES);
        let tail_start = old.len().saturating_sub(SAMPLE_BYTES);
        new.get(..head_len) == Some(&old[..head_len])
            && new.get(tail_start..old.len()) == Some(&old[tail_start..])
    }

    pub fn file_name(&self) -> String {
        self.path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.display().to_string())
    }

    #[inline]
    pub fn encoding(&self) -> Encoding {
        self.encoding
    }

    /// 文件头 BOM 的字节数。第一行的原始切片里含 BOM，渲染前要跳过。
    #[inline]
    pub fn bom_len(&self) -> usize {
        self.bom_len
    }

    /// 手动覆盖编码（UI 上的编码菜单）。不影响已建好的行索引——
    /// 菜单中的编码都是 ASCII 兼容的字节流，`b'\n'` 位置不变。
    pub fn set_encoding(&mut self, enc: Encoding) {
        self.encoding = enc;
    }

    /// 把 `[start, end)` 解码成字符串。非法字节走替换字符，绝不 panic。
    pub fn decode(&self, start: u64, end: u64) -> std::borrow::Cow<'_, str> {
        let data = self.data();
        let mut s = (start as usize).min(data.len());
        let e = (end as usize).clamp(s, data.len());
        // 文件头的 BOM 不该出现在第一行的正文里。
        if s == 0 {
            s = self.bom_len.min(e);
        }
        let bytes = &data[s..e];
        self.encoding.decode_bytes(bytes)
    }
}

fn looks_like_utf16le_log(data: &[u8]) -> bool {
    if data.starts_with(b"\xEF\xBB\xBF")
        || data.starts_with(b"\xFF\xFE")
        || data.starts_with(b"\xFE\xFF")
    {
        return false;
    }
    // Look at the opening line. Later lines may contain isolated malformed
    // bytes that shift the even/odd layout of the rest of the file.
    let pairs = data
        .chunks_exact(2)
        .take(128)
        .take_while(|pair| *pair != b"\n\0");
    let (mut ascii, mut total) = (0, 0);
    for pair in pairs {
        total += 1;
        if pair[1] == 0 && is_log_ascii(pair[0]) {
            ascii += 1;
        }
    }
    ascii >= 8 && ascii * 4 >= total * 3
}

fn is_log_ascii(byte: u8) -> bool {
    byte.is_ascii_graphic() || matches!(byte, b' ' | b'\t' | b'\r')
}

fn has_utf16le_ascii_prefix(data: &[u8]) -> bool {
    data.get(..8).is_some_and(|prefix| {
        prefix
            .chunks_exact(2)
            .all(|pair| pair[1] == 0 && is_log_ascii(pair[0]))
    })
}

fn map_utf16le_as_utf8(data: &[u8]) -> io::Result<Mmap> {
    let file = temporary_snapshot()?;
    let mut output = BufWriter::with_capacity(256 * 1024, &file);
    let mut scratch = [0; 64 * 1024];
    let mut line_start = 0;
    let mut batch_start = 0;
    for lf in memchr_iter(b'\n', data) {
        if data.get(lf + 1) != Some(&0) {
            continue;
        }
        let next = lf + 2;
        if (lf - line_start) % 2 != 0 {
            // Recover alignment at a complete CRLF followed by another
            // UTF-16LE log line. An arbitrary 0x0A inside a code unit isn't a break.
            if lf < line_start + 2
                || &data[lf - 2..lf] != b"\r\0"
                || (next < data.len()
                    && !data[next..].starts_with(b"\r\0\n\0")
                    && !has_utf16le_ascii_prefix(&data[next..]))
            {
                continue;
            }
            write_utf16le(&data[batch_start..line_start], &mut scratch, &mut output)?;
            let line = &data[line_start..lf - 2];
            let shifted = (1..line.len())
                .step_by(2)
                .find(|&pos| has_utf16le_ascii_prefix(&line[pos..]))
                .unwrap_or(line.len());
            write_utf16le(&line[..shifted], &mut scratch, &mut output)?;
            write_utf16le(&line[shifted..], &mut scratch, &mut output)?;
            output.write_all(b"\r\n")?;
            batch_start = next;
        }
        line_start = next;
    }
    write_utf16le(&data[batch_start..], &mut scratch, &mut output)?;
    output.flush()?;
    // SAFETY: Only this function can write the private snapshot. It is fully
    // written before mapping, and the file is never modified after this point.
    unsafe { Mmap::map(&file) }
}

fn write_utf16le(mut data: &[u8], scratch: &mut [u8], output: &mut impl Write) -> io::Result<()> {
    let mut decoder = UTF_16LE.new_decoder_without_bom_handling();
    loop {
        let (result, read, written, _) = decoder.decode_to_utf8(data, scratch, true);
        output.write_all(&scratch[..written])?;
        if result == CoderResult::InputEmpty {
            return Ok(());
        }
        data = &data[read..];
    }
}

fn temporary_snapshot() -> io::Result<File> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(windows)]
    {
        const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;
        options.custom_flags(FILE_FLAG_DELETE_ON_CLOSE);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    loop {
        let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("logd-{}-{sequence}.tmp", std::process::id()));
        match options.open(&path) {
            Ok(file) => {
                #[cfg(not(windows))]
                std::fs::remove_file(path)?;
                return Ok(file);
            }
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error),
        }
    }
}

fn open_log_file(path: &Path) -> std::io::Result<File> {
    let mut options = OpenOptions::new();
    options.read(true);

    #[cfg(windows)]
    {
        // Keep the reader invisible to a live logger: it may append, rotate,
        // replace, or delete the path while our snapshot mapping is alive.
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;
        const FILE_SHARE_DELETE: u32 = 0x0000_0004;
        options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE);
    }

    options.open(path)
}

/// 返回 (编码, BOM 字节数)。
fn detect_encoding(data: &[u8]) -> Result<(Encoding, usize)> {
    if data.starts_with(&[0xEF, 0xBB, 0xBF]) {
        return Ok((Encoding::Utf8, 3));
    }
    if data.starts_with(&[0xFF, 0xFE]) || data.starts_with(&[0xFE, 0xFF]) {
        bail!("检测到 UTF-16 BOM。logd 的行索引基于字节扫描 '\\n'，不支持 UTF-16，请先转成 UTF-8");
    }

    // 采样头部，能过 UTF-8 校验就当 UTF-8，否则回落 GB18030。
    let sample = &data[..data.len().min(64 * 1024)];
    match std::str::from_utf8(sample) {
        Ok(_) => Ok((Encoding::Utf8, 0)),
        // 采样正好切在多字节序列中间：error_len() == None，不算真错。
        Err(e)
            if e.error_len().is_none()
                && std::str::from_utf8(&sample[..e.valid_up_to()]).is_ok() =>
        {
            Ok((Encoding::Utf8, 0))
        }
        Err(_) => Ok((Encoding::Gb18030, 0)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    use std::io::Write;

    #[test]
    fn detects_utf8_bom() {
        let mut d = vec![0xEF, 0xBB, 0xBF];
        d.extend_from_slice(b"hello\n");
        assert_eq!(detect_encoding(&d).unwrap(), (Encoding::Utf8, 3));
    }

    #[test]
    fn detects_plain_utf8_with_chinese() {
        let d = "曝光表 AEtable\n".as_bytes();
        assert_eq!(detect_encoding(d).unwrap(), (Encoding::Utf8, 0));
    }

    #[test]
    fn falls_back_to_gb18030() {
        let (d, _, _) = encoding_rs::GB18030.encode("曝光表 AEtable\n");
        assert_eq!(detect_encoding(&d).unwrap(), (Encoding::Gb18030, 0));
    }

    #[test]
    fn rejects_utf16() {
        assert!(detect_encoding(&[0xFF, 0xFE, 0x41, 0x00]).is_err());
    }

    #[test]
    fn searches_bomless_utf16le_across_misaligned_lines() {
        use crate::{scan_query_all, CompileOptions, LineIndex, Progress, Query, ScanOutcome};

        fn wide(text: &str) -> impl Iterator<Item = u8> + '_ {
            text.encode_utf16().flat_map(u16::to_le_bytes)
        }

        let directory =
            std::env::temp_dir().join(format!("logd-utf16-test-{}", std::process::id()));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("main.txt");
        let data = wide("--------- beginning of main\r\nvalid ̊઀ line\nshifted ")
            .chain([b'+'])
            .chain(wide("? [PDCoreFlow] 曝光🔍\r\nnext [PDCoreFlow]"))
            .collect::<Vec<_>>();
        std::fs::write(&path, &data).unwrap();

        let source = FileSource::open(&path).unwrap();
        assert_eq!(source.disk_len(), data.len() as u64);
        assert!(source.is_transcoded());
        assert_eq!(source.encoding(), Encoding::Utf8);
        let index = LineIndex::build_full(source.data(), &Progress::default()).unwrap();
        assert_eq!(index.total_lines, 4);
        let query = Query::parse("\"PDcoreFlow\"", CompileOptions::default()).unwrap();
        let outcome = scan_query_all(source.data(), &index, &query, &Progress::default());
        assert!(matches!(outcome, Some(ScanOutcome::Matched(lines)) if lines == [2, 3]));
        let mut spans = Vec::new();
        index.line_spans(source.data(), 1, 3, &mut spans);
        assert_eq!(source.decode(spans[0].0, spans[0].1), "valid ̊઀ line");
        assert_eq!(
            source.decode(spans[1].0, spans[1].1),
            "shifted �? [PDCoreFlow] 曝光🔍"
        );
        assert_eq!(source.decode(spans[2].0, spans[2].1), "next [PDCoreFlow]");
        drop(source);
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[test]
    fn truncated_multibyte_at_sample_edge_is_still_utf8() {
        // 用一个超过 64KB 的串，让采样边界落在汉字中间
        let mut s = String::new();
        while s.len() < 64 * 1024 + 1 {
            s.push('曝');
        }
        assert_eq!(detect_encoding(s.as_bytes()).unwrap(), (Encoding::Utf8, 0));
    }

    #[test]
    fn every_supported_encoding_decodes_ascii() {
        for encoding in Encoding::ALL {
            let (text, had_errors) = encoding.codec().decode_without_bom_handling(b"log line");
            assert_eq!(text, "log line", "{}", encoding.label());
            assert!(!had_errors, "{}", encoding.label());
        }
    }

    #[test]
    fn decodes_big5_when_selected() {
        let (bytes, _, had_errors) = encoding_rs::BIG5.encode("繁體日誌");
        assert!(!had_errors);
        let source = FileSource::from_bytes_for_test(bytes.into_owned(), Encoding::Big5);
        assert_eq!(source.decode(0, source.len()), "繁體日誌");
    }

    #[test]
    fn append_only_source_preserves_sampled_prefix() {
        let previous = FileSource::from_bytes_for_test(b"one\ntwo\n".to_vec(), Encoding::Utf8);
        let appended =
            FileSource::from_bytes_for_test(b"one\ntwo\nthree\n".to_vec(), Encoding::Utf8);
        let replaced =
            FileSource::from_bytes_for_test(b"different content\n".to_vec(), Encoding::Utf8);

        assert!(appended.preserves_prefix(&previous));
        assert!(!replaced.preserves_prefix(&previous));
    }

    #[cfg(windows)]
    #[test]
    fn mapped_source_does_not_lock_live_log() {
        let directory = std::env::temp_dir().join(format!(
            "logd-no-lock-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("live.log");
        let rotated = directory.join("live.log.1");
        std::fs::write(&path, b"first\n").unwrap();

        let source = FileSource::open(&path).unwrap();

        OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"second\n")
            .unwrap();
        std::fs::rename(&path, &rotated).unwrap();
        std::fs::remove_file(&rotated).unwrap();

        // The mapped snapshot remains readable after normal log rotation.
        assert_eq!(source.data(), b"first\n");
        drop(source);
        std::fs::remove_dir(&directory).unwrap();
    }
}
