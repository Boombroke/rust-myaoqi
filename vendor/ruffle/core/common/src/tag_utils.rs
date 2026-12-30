use crate::sandbox::SandboxType;

use gc_arena::{Collect, Gc, GcWeak, Mutation};
use std::fmt::{Debug, Formatter};
use std::hash::{Hash, Hasher};
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock};
use swf::{Fixed8, HeaderExt, Rectangle, Twips};
use url::Url;

static SWFD_CACHE_DIR: OnceLock<PathBuf> = OnceLock::new();

/// Configures the persistent on-disk pre-decompressed SWF (`.swfd`) cache directory.
pub fn set_swfd_cache_dir(dir: PathBuf) {
    let _ = std::fs::create_dir_all(&dir);
    let _ = SWFD_CACHE_DIR.set(dir);
}

fn hash_bytes_128(data: &[u8]) -> (u64, u64) {
    let mut h1: u64 = 0xcbf29ce484222325;
    let mut h2: u64 = 0x84222325cbf29ce4 ^ (data.len() as u64);
    for chunk in data.chunks(8) {
        let mut v = 0u64;
        for (i, &b) in chunk.iter().enumerate() {
            v |= (b as u64) << (i * 8);
        }
        h1 ^= v;
        h1 = h1.wrapping_mul(0x100000001b3);
        h2 = h2.wrapping_add(v ^ (v >> 33));
        h2 = h2.wrapping_mul(0xff51afd7ed558ccd);
    }
    h1 ^= h1 >> 33;
    h2 ^= h2 >> 33;
    (h1, h2)
}

fn try_load_swfd_cache(swf_data: &[u8]) -> Option<swf::SwfBuf> {
    if swf_data.len() < 16_384 || swf_data.starts_with(b"FWS") {
        return None;
    }
    let dir = SWFD_CACHE_DIR.get()?;
    let (h1, h2) = hash_bytes_128(swf_data);
    let path = dir.join(format!("{h1:016x}{h2:016x}.swfd"));
    let raw = std::fs::read(&path).ok()?;
    if raw.len() < 24 || &raw[0..8] != b"SWFD0001" {
        return None;
    }
    let stored_len = u64::from_le_bytes(raw[8..16].try_into().ok()?) as usize;
    let stored_h1 = u64::from_le_bytes(raw[16..24].try_into().ok()?);
    if stored_len != swf_data.len() || stored_h1 != h1 {
        return None;
    }
    swf::read::decompress_swf(&raw[24..]).ok()
}

fn save_swfd_cache(swf_data: &[u8], fws_bytes: &[u8]) {
    if swf_data.len() < 16_384 || swf_data.starts_with(b"FWS") || fws_bytes.len() > 32 * 1024 * 1024
    {
        return;
    }
    let Some(dir) = SWFD_CACHE_DIR.get() else {
        return;
    };
    let (h1, h2) = hash_bytes_128(swf_data);
    let path = dir.join(format!("{h1:016x}{h2:016x}.swfd"));
    if path.exists() {
        return;
    }
    let tmp = dir.join(format!("{h1:016x}{h2:016x}.tmp"));
    let mut out = Vec::with_capacity(24 + fws_bytes.len());
    out.extend_from_slice(b"SWFD0001");
    out.extend_from_slice(&(swf_data.len() as u64).to_le_bytes());
    out.extend_from_slice(&h1.to_le_bytes());
    out.extend_from_slice(fws_bytes);
    if std::fs::write(&tmp, &out).is_ok() {
        let _ = std::fs::rename(&tmp, &path);
    } else {
        let _ = std::fs::remove_file(&tmp);
    }
}

pub type SwfStream<'a> = swf::read::Reader<'a>;

/// A shared pointer to a `SwfMovieData`.
#[derive(Clone, Collect, Copy, Debug)]
#[collect(no_drop)]
pub struct SwfMovie<'gc>(Gc<'gc, SwfMovieData>);

impl<'gc> SwfMovie<'gc> {
    pub fn new(mc: &Mutation<'gc>, data: SwfMovieData) -> Self {
        SwfMovie(Gc::new(mc, data))
    }

    pub fn downgrade(self) -> SwfMovieWeak<'gc> {
        SwfMovieWeak(Gc::downgrade(self.0))
    }

    pub fn as_ptr(self) -> *const SwfMovieData {
        Gc::as_ptr(self.0)
    }

    pub fn ptr_eq(this: &Self, other: &Self) -> bool {
        std::ptr::eq(this.as_ptr(), other.as_ptr())
    }
}

impl Deref for SwfMovie<'_> {
    type Target = SwfMovieData;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl PartialEq for SwfMovie<'_> {
    fn eq(&self, other: &Self) -> bool {
        Gc::ptr_eq(self.0, other.0)
    }
}

impl Eq for SwfMovie<'_> {}

impl Hash for SwfMovie<'_> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        Gc::as_ptr(self.0).hash(state);
    }
}

/// Like `SwfMovie`, but is a weak reference.
#[derive(Clone, Collect, Copy, Debug)]
#[collect(no_drop)]
pub struct SwfMovieWeak<'gc>(GcWeak<'gc, SwfMovieData>);

impl<'gc> SwfMovieWeak<'gc> {
    pub fn upgrade(&self, mc: &Mutation<'gc>) -> Option<SwfMovie<'gc>> {
        self.0.upgrade(mc).map(SwfMovie)
    }
}

// Bundles the a data buffer with its SWF version, so `SwfSlice::read_from` can construct
// a reader (which needs to specify the SWF version) without having access to the full
// `SwfMovieData`.
type SwfBufAndVersion = (Vec<u8>, u8);

/// An open, fully parsed SWF movie ready to play back, either in a Player or a
/// MovieClip.
#[derive(Clone, Collect)]
#[collect(require_static)]
pub struct SwfMovieData {
    /// The SWF header parsed from the data stream.
    header: HeaderExt,

    /// Uncompressed SWF data (and version).
    data: Arc<SwfBufAndVersion>,

    /// The URL the SWF was downloaded from.
    url: String,

    /// The URL that triggered the SWF load.
    loader_url: Option<String>,

    /// Any parameters provided when loading this movie (also known as 'flashvars'),
    /// as a list of key-value pairs.
    parameters: Vec<(String, String)>,

    /// The suggest encoding for this SWF.
    encoding: &'static swf::Encoding,

    /// The compressed length of the entire datastream
    compressed_len: usize,

    /// Whether this SwfMovieData actually represents a loaded movie or fills in for
    /// something else, like an loaded image, filler movie, or error state.
    is_movie: bool,

    /// Whether this movie should be interpreted as AVM1, regardless of what the
    /// header declares.
    force_avm1: bool,

    /// Whether this movie was loaded using `Loader.loadBytes`.
    ///
    /// If this is `true`, the `url` field is likely meaningless, as the movie
    /// was loaded from bytes, not a URL. If this is `true`, an HTTP status
    /// event will not be fired on the `loaderInfo` of this movie.
    is_from_bytes: bool,

    /// Security sandbox type enforced for this movie.
    ///
    /// It absolutely cannot be changed after constructing
    /// the object in order to ensure proper sandboxing.
    sandbox_type: SandboxType,

    /// Pre-parsed ABC bytecode modules decoded on background threads during SWF load
    /// so `Avm2::do_abc` avoids blocking the main thread on multi-MB DoAbc tags.
    preparsed_abcs: Arc<Mutex<Vec<((usize, usize), swf::avm2::types::AbcFile)>>>,
}

impl SwfMovieData {
    /// Construct an empty movie.
    pub fn empty(swf_version: u8, loader_url: Option<String>) -> Self {
        let url = "file:///".to_string();
        let header = HeaderExt::default_with_swf_version(swf_version);

        // TODO What sandbox type should we use here?
        let sandbox_type = SandboxType::infer(url.as_str(), &header);
        Self {
            data: Arc::new((Vec::new(), header.version())),
            header,
            url,
            loader_url,
            parameters: Vec::new(),
            encoding: swf::UTF_8,
            compressed_len: 0,
            is_movie: false,
            force_avm1: false,
            is_from_bytes: false,
            sandbox_type,
            preparsed_abcs: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Construct an empty movie with a fake `compressed_len`.
    /// This is used by `Loader` when firing an initial `progress` event:
    /// `LoaderInfo.bytesTotal` is set to the actual value, but no data is available,
    /// and `LoaderInfo.parameters` is empty.
    pub fn fake_with_compressed_len(
        swf_version: u8,
        loader_url: Option<String>,
        compressed_len: usize,
    ) -> Self {
        let url = "file:///".to_string();
        let header = HeaderExt::default_with_swf_version(swf_version);

        // TODO What sandbox type should we use here?
        let sandbox_type = SandboxType::infer(url.as_str(), &header);
        Self {
            data: Arc::new((Vec::new(), header.version())),
            header,
            compressed_len,
            url,
            loader_url,
            parameters: Vec::new(),
            encoding: swf::UTF_8,
            is_movie: false,
            force_avm1: false,
            is_from_bytes: false,
            sandbox_type,
            preparsed_abcs: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Like `fake_with_compressed_len`, but uses actual data.
    /// This is used when loading a Bitmap to expose the underlying content
    pub fn fake_with_compressed_data(
        swf_version: u8,
        loader_url: Option<String>,
        mut compressed_data: Vec<u8>,
    ) -> Self {
        let url = "file:///".to_string();
        let header = HeaderExt::default_with_swf_version(swf_version);
        let compressed_len = compressed_data.len();
        compressed_data.shrink_to_fit();

        // TODO What sandbox type should we use here?
        let sandbox_type = SandboxType::infer(url.as_str(), &header);
        Self {
            data: Arc::new((compressed_data, header.version())),
            header,
            url,
            loader_url,
            parameters: Vec::new(),
            encoding: swf::UTF_8,
            compressed_len,
            is_movie: false,
            force_avm1: false,
            is_from_bytes: false,
            sandbox_type,
            preparsed_abcs: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Constructs the error state movie stub in which some attributes have certain
    /// error values to signal that no valid file could be loaded.
    ///
    /// This happens if no file could be loaded or if the loaded content is no valid
    /// supported content.
    pub fn error_movie(movie_url: String) -> Self {
        let header = HeaderExt::default_error_header();

        // TODO What sandbox type should we use here?
        let sandbox_type = SandboxType::infer(movie_url.as_str(), &header);
        Self {
            data: Arc::new((Vec::new(), header.version())),
            header,
            url: movie_url,
            loader_url: None,
            parameters: Vec::new(),
            encoding: swf::UTF_8,
            compressed_len: 0,
            is_movie: false,
            force_avm1: false,
            is_from_bytes: false,
            sandbox_type,
            preparsed_abcs: Arc::new(Mutex::new(Vec::new())),
        }
    }

    /// Construct a movie based on the contents of the SWF datastream. If the
    /// SWF was loaded specifically from the AVM2 method `Loader.loadBytes`,
    /// this method accepts extra information as a `LoadBytesInfo`.
    pub fn from_data(
        swf_data: &[u8],
        url: String,
        loader_url: Option<String>,
        load_bytes_info: Option<LoadBytesInfo>,
    ) -> Result<Self, swf::error::Error> {
        let compressed_len = swf_data.len();
        let mut swf_buf = if let Some(cached) = try_load_swfd_cache(swf_data) {
            cached
        } else if SWFD_CACHE_DIR.get().is_some()
            && swf_data.len() >= 16_384
            && !swf_data.starts_with(b"FWS")
        {
            let fws = swf::read::decompress_to_fws(swf_data)?;
            save_swfd_cache(swf_data, &fws);
            swf::read::decompress_swf(&fws[..])?
        } else {
            swf::read::decompress_swf(swf_data)?
        };
        swf_buf.data.shrink_to_fit();
        let encoding = swf::SwfStr::encoding_for_version(swf_buf.header.version());

        // The loader SWF has full control over the tags of a SWF loaded using
        // `Loader.loadBytes`, so if we were to use the sandbox type declared in
        // that SWF's header, the SWF could break sandboxing. Instead, always
        // use the sandbox type of the loader SWF, to ensure that it can't load
        // a child SWF with different sandboxing.
        let sandbox_type = load_bytes_info
            .map(|i| i.loader_sandbox_type)
            .unwrap_or_else(|| SandboxType::infer(url.as_str(), &swf_buf.header));

        let mut movie = Self {
            data: Arc::new((swf_buf.data, swf_buf.header.version())),
            header: swf_buf.header,
            url,
            loader_url,
            parameters: Vec::new(),
            encoding,
            compressed_len,
            is_movie: true,
            force_avm1: false,
            is_from_bytes: load_bytes_info.is_some(),
            sandbox_type,
            preparsed_abcs: Arc::new(Mutex::new(Vec::new())),
        };
        movie.append_parameters_from_url();
        Ok(movie)
    }

    /// Construct a movie based on a loaded image (JPEG, GIF or PNG).
    pub fn from_loaded_image(
        url: String,
        is_from_bytes: bool,
        length: usize,
        width: u32,
        height: u32,
    ) -> Self {
        let stage_size = Rectangle::ZERO
            .with_width(Twips::from_pixels_i32(width as i32))
            .with_height(Twips::from_pixels_i32(height as i32));
        let header = HeaderExt::default_with_uncompressed_len(length as i32, stage_size);
        let sandbox_type = SandboxType::infer(url.as_str(), &header);
        let mut movie = Self {
            data: Arc::new((Vec::new(), header.version())),
            header,
            url,
            loader_url: None,
            parameters: Vec::new(),
            encoding: swf::UTF_8,
            compressed_len: length,
            is_movie: false,
            force_avm1: false,
            is_from_bytes,
            sandbox_type,
            preparsed_abcs: Arc::new(Mutex::new(Vec::new())),
        };
        movie.append_parameters_from_url();
        movie
    }

    fn append_parameters_from_url(&mut self) {
        match Url::parse(&self.url) {
            Ok(url) => {
                for (key, value) in url.query_pairs() {
                    self.parameters.push((key.into_owned(), value.into_owned()));
                }
            }
            Err(e) => {
                tracing::error!(
                    "Failed to parse loader URL when extracting query parameters: {}",
                    e
                );
            }
        }
    }

    pub fn header(&self) -> &HeaderExt {
        &self.header
    }

    /// Get the version of the SWF.
    pub fn version(&self) -> u8 {
        self.header.version()
    }

    pub fn data(&self) -> &[u8] {
        &self.data.0
    }

    /// Returns the suggested string encoding for the given SWF version.
    /// For SWF version 6 and higher, this is always UTF-8.
    /// For SWF version 5 and lower, this is locale-dependent,
    /// and we default to WINDOWS-1252.
    pub fn encoding(&self) -> &'static swf::Encoding {
        self.encoding
    }

    /// The width of the movie in twips.
    pub fn width(&self) -> Twips {
        self.header.stage_size().width()
    }

    /// The height of the movie in twips.
    pub fn height(&self) -> Twips {
        self.header.stage_size().height()
    }

    /// Get the URL this SWF was fetched from.
    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn set_url(&mut self, url: String) {
        self.url = url;
    }

    pub fn set_force_avm1(&mut self) {
        self.force_avm1 = true;
    }

    pub fn is_from_bytes(&self) -> bool {
        self.is_from_bytes
    }

    /// Get the URL that triggered the fetch of this SWF.
    pub fn loader_url(&self) -> Option<&str> {
        self.loader_url.as_deref()
    }

    pub fn parameters(&self) -> &[(String, String)] {
        &self.parameters
    }

    pub fn append_parameters(&mut self, params: impl IntoIterator<Item = (String, String)>) {
        self.parameters.extend(params);
    }

    pub fn compressed_len(&self) -> usize {
        self.compressed_len
    }

    pub fn uncompressed_len(&self) -> i32 {
        self.header.uncompressed_len()
    }

    /// Whether the SWF's FileAttributes tag declares the SWF to be AVM2.
    pub fn is_declared_action_script_3(&self) -> bool {
        self.header.is_action_script_3()
    }

    /// Whether this `SwfMovieData` should be interpreted as AVM2.
    ///
    /// This usually is the same as `is_declared_action_script_3`, but will
    /// return false if this is an AVM2 movie loaded by AVM1 (which we mark by
    /// setting `force_avm1` to true).
    pub fn is_action_script_3(&self) -> bool {
        self.header.is_action_script_3() && !self.force_avm1
    }

    pub fn stage_size(&self) -> &Rectangle<Twips> {
        self.header.stage_size()
    }

    pub fn num_frames(&self) -> u16 {
        self.header.num_frames()
    }

    pub fn frame_rate(&self) -> Fixed8 {
        self.header.frame_rate()
    }

    pub fn is_movie(&self) -> bool {
        self.is_movie
    }

    pub fn sandbox_type(&self) -> SandboxType {
        self.sandbox_type
    }

    /// Pre-parses embedded `DoAbc`/`DoAbc2` bytecode modules on a background worker thread
    /// before this `SwfMovieData` is handed to the main thread.
    pub fn preparse_abcs_in_background(&self) {
        if !self.is_action_script_3() || self.data.0.is_empty() {
            return;
        }
        let base_ptr = self.data.0.as_ptr() as usize;
        let base_len = self.data.0.len();
        let mut reader = swf::read::Reader::new(&self.data.0, self.header.version());
        let mut parsed = Vec::new();
        while let Ok((tag_code, tag_len)) = reader.read_tag_code_and_length() {
            if tag_len > reader.get_ref().len() {
                break;
            }
            let tag_slice = &reader.get_ref()[..tag_len];
            let rest = &reader.get_ref()[tag_len..];
            if tag_code == swf::TagCode::End as u16 {
                break;
            } else if tag_code == swf::TagCode::DoAbc as u16 {
                if let Ok(abc) = swf::avm2::read::Reader::new(tag_slice).read() {
                    let p = tag_slice.as_ptr() as usize;
                    if p >= base_ptr && p + tag_slice.len() <= base_ptr + base_len {
                        parsed.push(((p - base_ptr, tag_slice.len()), abc));
                    }
                }
            } else if tag_code == swf::TagCode::DoAbc2 as u16 && tag_slice.len() > 4 {
                if let Some(nul_pos) = tag_slice[4..].iter().position(|&b| b == 0) {
                    let abc_data = &tag_slice[4 + nul_pos + 1..];
                    if !abc_data.is_empty() {
                        if let Ok(abc) = swf::avm2::read::Reader::new(abc_data).read() {
                            let p = abc_data.as_ptr() as usize;
                            if p >= base_ptr && p + abc_data.len() <= base_ptr + base_len {
                                parsed.push(((p - base_ptr, abc_data.len()), abc));
                            }
                        }
                    }
                }
            }
            *reader.get_mut() = rest;
        }
        if !parsed.is_empty()
            && let Ok(mut guard) = self.preparsed_abcs.lock()
        {
            *guard = parsed;
        }
    }

    /// Takes a pre-parsed `AbcFile` matching the exact byte slice inside `self.data`,
    /// avoiding redundant main-thread ABC binary decoding during `Avm2::do_abc`.
    pub fn take_preparsed_abc(&self, abc_slice: &[u8]) -> Option<swf::avm2::types::AbcFile> {
        let base_ptr = self.data.0.as_ptr() as usize;
        let base_len = self.data.0.len();
        let p = abc_slice.as_ptr() as usize;
        if p < base_ptr || p + abc_slice.len() > base_ptr + base_len {
            return None;
        }
        let key = (p - base_ptr, abc_slice.len());
        let mut guard = self.preparsed_abcs.lock().ok()?;
        let idx = guard.iter().position(|(k, _)| *k == key)?;
        Some(guard.swap_remove(idx).1)
    }

    /// Releases any remaining pre-parsed `AbcFile` ASTs after a movie finishes preloading.
    pub fn clear_preparsed_abcs(&self) {
        if let Ok(mut guard) = self.preparsed_abcs.lock() {
            if !guard.is_empty() {
                guard.clear();
                guard.shrink_to_fit();
            }
        }
    }
}

impl Debug for SwfMovieData {
    fn fmt(&self, f: &mut Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SwfMovieData")
            .field("header", &self.header)
            .field("data", &self.data.0.len())
            .field("url", &self.url)
            .field("loader_url", &self.loader_url)
            .field("parameters", &self.parameters)
            .field("encoding", &self.encoding)
            .field("compressed_len", &self.compressed_len)
            .field("is_movie", &self.is_movie)
            .field("sandbox_type", &self.sandbox_type)
            .finish()
    }
}

/// A shared-ownership reference to some portion of an SWF datastream.
#[derive(Debug, Clone, Collect)]
#[collect(no_drop)]
pub struct SwfSlice {
    entire_data: Arc<SwfBufAndVersion>,
    pub start: usize,
    pub end: usize,
}

impl<'gc> From<SwfMovie<'gc>> for SwfSlice {
    fn from(movie: SwfMovie<'gc>) -> Self {
        let end = movie.data().len();

        Self {
            entire_data: movie.data.clone(),
            start: 0,
            end,
        }
    }
}

impl AsRef<[u8]> for SwfSlice {
    #[inline]
    fn as_ref(&self) -> &[u8] {
        self.data()
    }
}

impl SwfSlice {
    /// Creates an empty SwfSlice.
    #[inline]
    pub fn empty(movie: SwfMovie<'_>) -> Self {
        Self {
            entire_data: movie.data.clone(),
            start: 0,
            end: 0,
        }
    }

    /// Creates an empty SwfSlice of the same movie.
    #[inline]
    pub fn copy_empty(&self) -> Self {
        Self {
            entire_data: self.entire_data.clone(),
            start: 0,
            end: 0,
        }
    }

    /// Construct a new SwfSlice from a regular slice.
    ///
    /// This function panics if the given slice is not a subslice of the current
    /// slice.
    pub fn to_subslice(&self, slice: &[u8]) -> Self {
        let self_pval = self.entire_data.0.as_ptr() as usize;
        let slice_pval = slice.as_ptr() as usize;

        if (self_pval + self.start) <= slice_pval && slice_pval < (self_pval + self.end) {
            Self {
                entire_data: self.entire_data.clone(),
                start: slice_pval - self_pval,
                end: (slice_pval - self_pval) + slice.len(),
            }
        } else {
            self.copy_empty()
        }
    }

    /// Construct a new SwfSlice from a movie subslice.
    ///
    /// This function allows subslices outside the current slice to be formed,
    /// as long as they are valid subslices of the movie itself.
    pub fn to_unbounded_subslice(&self, slice: &[u8]) -> Self {
        let self_pval = self.entire_data.0.as_ptr() as usize;
        let self_len = self.entire_data.0.len();
        let slice_pval = slice.as_ptr() as usize;

        if self_pval <= slice_pval && slice_pval < (self_pval + self_len) {
            Self {
                entire_data: self.entire_data.clone(),
                start: slice_pval - self_pval,
                end: (slice_pval - self_pval) + slice.len(),
            }
        } else {
            self.copy_empty()
        }
    }

    /// Construct a new SwfSlice from a SwfStream.
    ///
    /// This is intended to allow constructing references to the contents of a
    /// given SWF tag.
    ///
    /// If the reader references a slice outside the bounds of the current
    /// slice, or the given reader refers to a different underlying movie, this
    /// function returns an empty slice.
    pub fn resize_to_reader(&self, reader: &SwfStream<'_>) -> Self {
        self.to_subslice(reader.get_ref())
    }

    /// Convert the SwfSlice into a standard data slice.
    pub fn data(&self) -> &[u8] {
        &self.entire_data.0[self.start..self.end]
    }

    /// Access the entire data of the movie backing this SwfSlice.
    pub fn entire_data(&self) -> &[u8] {
        &self.entire_data.0
    }

    /// Checks if this slice is empty
    pub fn is_empty(&self) -> bool {
        self.end == self.start
    }

    /// Construct a reader for this slice.
    ///
    /// The `from` parameter is the offset to start reading the slice from.
    pub fn read_from(&self, from: u64) -> swf::read::Reader<'_> {
        let swf_version = self.entire_data.1;
        swf::read::Reader::new(&self.data()[from as usize..], swf_version)
    }

    /// Get the length of the SwfSlice.
    pub fn len(&self) -> usize {
        self.end - self.start
    }
}

/// Extra information provided when a SWF is loaded using `Loader.loadBytes`
/// (as opposed to when it is loaded from a URL).
#[derive(Clone, Copy)]
pub struct LoadBytesInfo {
    pub loader_sandbox_type: SandboxType,
}
