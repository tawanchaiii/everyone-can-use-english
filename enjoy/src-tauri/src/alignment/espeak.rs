//! eSpeak-ng through its C API, set up the way echogarden's `eSpeakNGWorker` glue
//! (`espeak-ng` fork, `emscripten/espeakng_glue.cpp`) sets up its WASM build:
//! synchronous output, 100 ms buffers, IPA phoneme events, and
//! `espeakCHARS_UTF8 | espeakSSML | espeakPHONEMES` synthesis.
//!
//! The library is opened at run time (ADR-017): `ENJOY_ESPEAK_NG_LIB`, then
//! `libespeak-ng.1.dylib` next to the executable or in `../Frameworks`, then, in debug
//! builds, Homebrew. `ENJOY_ESPEAK_NG_DATA` names the folder holding `espeak-ng-data`;
//! without it a bundled `../Resources/espeak-ng-data` is used, else the library's default.

use libloading::Library;
use std::cell::RefCell;
use std::ffi::{CStr, CString, c_char, c_int, c_uint, c_void};
use std::path::PathBuf;
use std::sync::Mutex;

pub const SAMPLE_RATE: usize = 22_050;

#[repr(C)]
struct RawEvent {
    kind: c_int,
    unique_identifier: c_uint,
    text_position: c_int,
    length: c_int,
    audio_position: c_int,
    sample: c_int,
    user_data: *mut c_void,
    id: [u8; 8],
}

#[repr(C)]
struct RawVoice {
    name: *const c_char,
    languages: *const c_char,
    identifier: *const c_char,
    gender: u8,
    age: u8,
    variant: u8,
    xx1: u8,
    score: c_int,
    spare: *mut c_void,
}

type Callback = unsafe extern "C" fn(*mut i16, c_int, *mut RawEvent) -> c_int;

#[derive(Clone, Debug, PartialEq)]
pub enum EventKind {
    Word { id: i32 },
    Mark(String),
    Phoneme(String),
    End,
    Other,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    pub kind: EventKind,
    /// `audio_position`, in milliseconds.
    pub audio_ms: i32,
}

#[derive(Clone, Copy)]
pub struct Prosody {
    pub rate: i32,
    pub pitch: i32,
    pub range: i32,
}

pub struct Voice {
    pub identifier: String,
    pub languages: Vec<String>,
}

pub struct Espeak {
    _library: Library,
    synth_callback: unsafe extern "C" fn(Option<Callback>),
    set_parameter: unsafe extern "C" fn(c_int, c_int, c_int) -> c_int,
    set_voice_by_name: unsafe extern "C" fn(*const c_char) -> c_int,
    synth: unsafe extern "C" fn(
        *const c_void,
        usize,
        c_uint,
        c_int,
        c_uint,
        c_uint,
        *mut c_uint,
        *mut c_void,
    ) -> c_int,
    text_to_phonemes: unsafe extern "C" fn(*mut *const c_void, c_int, c_int) -> *const c_char,
    list_voices: unsafe extern "C" fn(*mut c_void) -> *const *const RawVoice,
    last_voice: Option<String>,
}

static LOCK: Mutex<()> = Mutex::new(());

/// Runs `f` with a freshly loaded eSpeak-ng, one caller at a time (its state is global).
/// eSpeak carries synthesis state (wave phase, pitch flutter) from one utterance into the
/// next, which moves word times by several milliseconds; reloading the library gives every
/// alignment the state echogarden's first synthesis sees, independent of earlier calls.
pub fn fresh<R>(f: impl FnOnce(&mut Espeak) -> Result<R, String>) -> Result<R, String> {
    let _guard = LOCK
        .lock()
        .map_err(|_| "eSpeak-ng is unavailable".to_string())?;
    let mut espeak = Espeak::load()?;
    f(&mut espeak)
}

fn library_candidates() -> Vec<PathBuf> {
    const NAME: &str = "libespeak-ng.1.dylib";
    let mut candidates: Vec<PathBuf> = std::env::var_os("ENJOY_ESPEAK_NG_LIB")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .into_iter()
        .collect();
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|e| e.parent().map(PathBuf::from))
    {
        candidates.push(dir.join(NAME));
        candidates.push(dir.join("../Frameworks").join(NAME));
    }
    if cfg!(debug_assertions) {
        candidates.push("/opt/homebrew/lib/libespeak-ng.1.dylib".into());
        candidates.push("/usr/local/lib/libespeak-ng.1.dylib".into());
    }
    candidates
}

fn data_dir() -> Option<CString> {
    let dir = std::env::var_os("ENJOY_ESPEAK_NG_DATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            let exe = std::env::current_exe().ok()?;
            let resources = exe.parent()?.join("../Resources");
            resources
                .join("espeak-ng-data")
                .is_dir()
                .then_some(resources)
        })?;
    CString::new(dir.to_string_lossy().into_owned()).ok()
}

macro_rules! symbol {
    ($library:expr, $name:literal) => {
        // SAFETY: the signature matches speak_lib.h for this symbol.
        *unsafe { $library.get(concat!($name, "\0").as_bytes()) }
            .map_err(|e| format!("eSpeak-ng symbol {}: {e}", $name))?
    };
}

impl Espeak {
    fn load() -> Result<Self, String> {
        let path = library_candidates()
            .into_iter()
            .find(|p| p.is_file())
            .ok_or("eSpeak-ng was not found: set ENJOY_ESPEAK_NG_LIB or install espeak-ng")?;
        // SAFETY: loading the eSpeak-ng library runs no initializers with preconditions.
        let library = unsafe { Library::new(&path) }.map_err(|e| format!("eSpeak-ng: {e}"))?;
        let initialize: unsafe extern "C" fn(c_int, c_int, *const c_char, c_int) -> c_int =
            symbol!(library, "espeak_Initialize");
        let data = data_dir();
        const SYNCHRONOUS: c_int = 2;
        const OPTIONS: c_int = 0x0001 | 0x0002 | 0x8000; // phoneme events, IPA names, don't exit
        // SAFETY: `data` outlives the call; eSpeak copies the path.
        let rate = unsafe {
            initialize(
                SYNCHRONOUS,
                100,
                data.as_ref().map_or(std::ptr::null(), |d| d.as_ptr()),
                OPTIONS,
            )
        };
        if rate != SAMPLE_RATE as c_int {
            return Err(format!(
                "eSpeak-ng failed to initialize ({rate}) from {}",
                path.display()
            ));
        }
        Ok(Espeak {
            synth_callback: symbol!(library, "espeak_SetSynthCallback"),
            set_parameter: symbol!(library, "espeak_SetParameter"),
            set_voice_by_name: symbol!(library, "espeak_SetVoiceByName"),
            synth: symbol!(library, "espeak_Synth"),
            text_to_phonemes: symbol!(library, "espeak_TextToPhonemes"),
            list_voices: symbol!(library, "espeak_ListVoices"),
            _library: library,
            last_voice: None,
        })
    }

    /// `setVoice`: only switches when the voice changes, like echogarden's `lastVoiceId`.
    fn set_voice(&mut self, voice: &str) -> Result<(), String> {
        if self.last_voice.as_deref() == Some(voice) {
            return Ok(());
        }
        let name = CString::new(voice).map_err(|e| e.to_string())?;
        // SAFETY: `name` is a valid C string for the duration of the call.
        if unsafe { (self.set_voice_by_name)(name.as_ptr()) } != 0 {
            return Err(format!("eSpeak-ng has no voice {voice}"));
        }
        self.last_voice = Some(voice.to_string());
        Ok(())
    }

    pub fn voices(&self) -> Vec<Voice> {
        let text = |p: *const c_char| {
            // SAFETY: eSpeak returns NUL-terminated strings that live as long as the voice list.
            (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
        };
        let mut voices = Vec::new();
        // SAFETY: a NULL spec lists every voice; the array ends with a NULL pointer.
        let mut list = unsafe { (self.list_voices)(std::ptr::null_mut()) };
        while !list.is_null() && !unsafe { *list }.is_null() {
            let voice = unsafe { &**list };
            // `languages` is (priority byte, NUL-terminated name)* ending with an empty name.
            let mut languages = Vec::new();
            let mut at = voice.languages;
            while !at.is_null() && unsafe { *at } != 0 {
                let name = unsafe { CStr::from_ptr(at.add(1)) };
                at = unsafe { at.add(2 + name.to_bytes().len()) };
                languages.push(name.to_string_lossy().into_owned());
            }
            voices.push(Voice {
                identifier: text(voice.identifier).unwrap_or_default(),
                languages,
            });
            list = unsafe { list.add(1) };
        }
        voices
    }

    /// `EspeakTTS.synthesize` for SSML input: 22.05 kHz samples and the events.
    pub fn synthesize(
        &mut self,
        ssml: &str,
        voice: &str,
        prosody: Prosody,
    ) -> Result<(Vec<f32>, Vec<Event>), String> {
        self.set_voice(voice)?;
        let text = CString::new(ssml).map_err(|e| e.to_string())?;
        SINK.with(|sink| *sink.borrow_mut() = Some((Vec::new(), Vec::new())));
        const UTF8_SSML_PHONEMES: c_uint = 1 | 0x10 | 0x100;
        // SAFETY: the callback only touches the thread-local sink; `text` outlives the synchronous call.
        let status = unsafe {
            (self.synth_callback)(Some(collect));
            (self.set_parameter)(1, prosody.rate, 0);
            (self.set_parameter)(2, 100, 0);
            (self.set_parameter)(3, prosody.pitch, 0);
            (self.set_parameter)(4, prosody.range, 0);
            let status = (self.synth)(
                text.as_ptr().cast(),
                ssml.len() + 1,
                0,
                1,
                0,
                UTF8_SSML_PHONEMES,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            );
            (self.synth_callback)(None);
            status
        };
        let (samples, events) = SINK
            .with(|sink| sink.borrow_mut().take())
            .unwrap_or_default();
        if status != 0 {
            return Err(format!("eSpeak-ng synthesis failed ({status})"));
        }
        Ok((
            samples.iter().map(|&s| f32::from(s) / 32768.0).collect(),
            events,
        ))
    }

    /// `textToPhonemes`: clauses joined with " | ", phonemes separated by `_`.
    pub fn text_to_phonemes(
        &mut self,
        text: &str,
        voice: &str,
        ipa: bool,
    ) -> Result<String, String> {
        self.set_voice(voice)?;
        let text = CString::new(text).map_err(|e| e.to_string())?;
        let mode = if ipa { 1 << 1 } else { 0 } | (i32::from(b'_') << 8);
        let mut pointer: *const c_void = text.as_ptr().cast();
        let mut result = String::new();
        while !pointer.is_null() {
            // SAFETY: `pointer` walks inside `text`; eSpeak sets it to NULL at the end.
            let phrase = unsafe { (self.text_to_phonemes)(&mut pointer, 0, mode) };
            if !phrase.is_null() {
                result.push_str(&unsafe { CStr::from_ptr(phrase) }.to_string_lossy());
            }
            if !pointer.is_null() {
                result.push_str(" | ");
            }
        }
        Ok(result)
    }
}

type Sink = (Vec<i16>, Vec<Event>);

thread_local! {
    static SINK: RefCell<Option<Sink>> = const { RefCell::new(None) };
}

unsafe extern "C" fn collect(wav: *mut i16, count: c_int, events: *mut RawEvent) -> c_int {
    SINK.with(|sink| {
        let mut sink = sink.borrow_mut();
        let Some((samples, list)) = sink.as_mut() else {
            return;
        };
        if !wav.is_null() && count > 0 {
            // SAFETY: eSpeak passes `count` valid samples.
            samples.extend_from_slice(unsafe { std::slice::from_raw_parts(wav, count as usize) });
        }
        let mut event = events;
        // SAFETY: the list ends with a LIST_TERMINATED (0) event.
        while !event.is_null() && unsafe { (*event).kind } != 0 {
            let raw = unsafe { &*event };
            let id_text = || {
                let end = raw.id.iter().position(|&b| b == 0).unwrap_or(raw.id.len());
                String::from_utf8_lossy(&raw.id[..end]).into_owned()
            };
            let kind = match raw.kind {
                1 => EventKind::Word {
                    id: i32::from_ne_bytes([raw.id[0], raw.id[1], raw.id[2], raw.id[3]]),
                },
                3 => {
                    let pointer = usize::from_ne_bytes(raw.id) as *const c_char;
                    // SAFETY: mark names are NUL-terminated strings owned by eSpeak during the callback.
                    EventKind::Mark(if pointer.is_null() {
                        String::new()
                    } else {
                        unsafe { CStr::from_ptr(pointer) }
                            .to_string_lossy()
                            .into_owned()
                    })
                }
                5 => EventKind::End,
                7 => EventKind::Phoneme(id_text()),
                _ => EventKind::Other,
            };
            list.push(Event {
                kind,
                audio_ms: raw.audio_position,
            });
            event = unsafe { event.add(1) };
        }
    });
    0
}
