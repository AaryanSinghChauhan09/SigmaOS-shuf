// SPDX-License-Identifier: GPL-3.0-or-later
//! Faithful port of GNU coreutils `shuf` (src/shuf.c) plus the gnulib
//! pieces it relies on: randread (file/getrandom sources), ISAAC-64
//! PRNG, randint (uniform bounded integers), and randperm (full and
//! sparse partial Fisher-Yates permutations).
//!
//! ISAAC_BITS=64 on this platform (SIZE_MAX == u64::MAX), so
//! isaac_word = u64, ISAAC_WORDS = 256, ISAAC_BYTES = 2048.
#![deny(unsafe_code)]

pub mod ffi;

use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::sync::OnceLock;

// ------------------------------------------------------------------
// quotearg: faithful port of gnulib quotearg (quotef/quoteaf/quote_locale)
// ------------------------------------------------------------------

/// Whether the locale codeset is UTF-8 (single-byte locales get ''
/// quotes and per-byte isprint checks, like MB_CUR_MAX == 1).
pub fn is_utf8_locale() -> bool {
    static UTF8: OnceLock<bool> = OnceLock::new();
    *UTF8.get_or_init(|| {
        if let Ok(out) = std::process::Command::new("locale")
            .arg("charmap")
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
        {
            if out.status.success() {
                let cs = String::from_utf8_lossy(&out.stdout).to_ascii_uppercase();
                let cs = cs.trim();
                if cs.contains("UTF-8") || cs.contains("UTF8") {
                    return true;
                }
                if !cs.is_empty() {
                    return false;
                }
            }
        }
        for var in ["LC_ALL", "LC_CTYPE", "LANG"] {
            if let Ok(v) = std::env::var(var) {
                if v.is_empty() {
                    continue;
                }
                let u = v.to_ascii_uppercase();
                return u.contains("UTF-8") || u.contains("UTF8");
            }
        }
        false
    })
}

fn unibyte_locale() -> bool {
    !is_utf8_locale()
}

#[derive(Clone, Copy, PartialEq)]
enum QStyle {
    ShellAlways,
    CQuote,
    Locale,
}

struct QState {
    out: Vec<u8>,
    elide: bool,
    style: QStyle,
    escaping: bool,
    pending_shell_escape_end: bool,
    encountered_single_quote: bool,
    all_compat: bool,
    unibyte: bool,
    qtt_colon: bool,
}

impl QState {
    #[inline]
    fn store(&mut self, c: u8) {
        self.out.push(c);
    }

    fn start_esc(&mut self) -> Result<(), ()> {
        if self.elide {
            return Err(());
        }
        self.escaping = true;
        if self.style == QStyle::ShellAlways && !self.pending_shell_escape_end {
            self.store(b'\'');
            self.store(b'$');
            self.store(b'\'');
            self.pending_shell_escape_end = true;
        }
        self.store(b'\\');
        Ok(())
    }

    fn end_esc(&mut self) {
        if self.pending_shell_escape_end && !self.escaping {
            self.store(b'\'');
            self.store(b'\'');
            self.pending_shell_escape_end = false;
        }
    }
}

fn locale_quotes() -> (&'static [u8], &'static [u8]) {
    if is_utf8_locale() {
        ("\u{2018}".as_bytes(), "\u{2019}".as_bytes())
    } else {
        (b"'", b"'")
    }
}

fn scan_mb(arg: &[u8], i: usize, unibyte: bool) -> (usize, bool) {
    if unibyte {
        let c = arg[i];
        return (1, (0x20..=0x7e).contains(&c));
    }
    let rest = &arg[i..];
    match std::str::from_utf8(rest) {
        Ok(s) => {
            let ch = s.chars().next().unwrap();
            (ch.len_utf8(), is_c32print(ch))
        }
        Err(e) => {
            let v = e.valid_up_to();
            if v > 0 {
                let ch = std::str::from_utf8(&rest[..v])
                    .unwrap()
                    .chars()
                    .next()
                    .unwrap();
                (ch.len_utf8(), is_c32print(ch))
            } else {
                (1, false)
            }
        }
    }
}

fn is_c32print(ch: char) -> bool {
    !ch.is_control()
}

#[derive(Default)]
pub struct QResult {
    out: Vec<u8>,
    pending_end: bool,
    all_compat: bool,
    encountered_sq: bool,
}

fn quotearg_pass(
    arg: &[u8],
    elide: bool,
    style: QStyle,
    qtt_colon: bool,
    pending0: bool,
) -> Result<QResult, ()> {
    let n = arg.len();
    let (left_quote, right_quote) = if style == QStyle::Locale {
        locale_quotes()
    } else {
        (&b"'"[..], &b"'"[..])
    };
    let quote_string: &[u8] = match style {
        QStyle::CQuote => b"\"",
        QStyle::Locale => right_quote,
        _ => b"'",
    };
    let is_shell = style == QStyle::ShellAlways;

    let mut q = QState {
        out: Vec::new(),
        elide,
        style,
        escaping: false,
        pending_shell_escape_end: pending0,
        encountered_single_quote: false,
        all_compat: true,
        unibyte: unibyte_locale(),
        qtt_colon,
    };

    match style {
        QStyle::CQuote => {
            if !elide {
                q.store(b'"');
            }
        }
        QStyle::Locale => {
            if !elide {
                for &b in left_quote {
                    q.store(b);
                }
            }
        }
        QStyle::ShellAlways => {
            if !elide {
                q.store(b'\'');
            }
        }
    }

    let mut i = 0usize;
    while i < n {
        q.escaping = false;
        let mut is_right_quote = false;
        if style != QStyle::ShellAlways
            && !quote_string.is_empty()
            && arg[i..].starts_with(quote_string)
        {
            if elide {
                return Err(());
            }
            is_right_quote = true;
        }

        let c = arg[i];
        let mut compat = false;
        let mut esc: Option<u8> = None;
        let mut mb: Option<(usize, bool)> = None;
        let mut pre: Option<&'static [u8]> = None;

        match c {
            0 => {
                q.start_esc()?;
                if style != QStyle::ShellAlways && i + 1 < n && arg[i + 1].is_ascii_digit() {
                    q.store(b'0');
                    q.store(b'0');
                }
                q.end_esc();
                q.store(b'0');
                if !compat {
                    q.all_compat = false;
                }
                i += 1;
                continue;
            }
            b'?' => {
                if is_shell && elide {
                    return Err(());
                }
            }
            0x07 => esc = Some(b'a'),
            0x08 => esc = Some(b'b'),
            0x0c => esc = Some(b'f'),
            b'\n' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b'n');
            }
            b'\r' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b'r');
            }
            b'\t' => {
                if is_shell && elide {
                    return Err(());
                }
                esc = Some(b't');
            }
            0x0b => esc = Some(b'v'),
            b'\\' => {
                if is_shell {
                    if elide {
                        return Err(());
                    }
                } else {
                    esc = Some(b'\\');
                }
            }
            b'{' | b'}' => {
                if n == 1 {
                    compat = true;
                    if is_shell && elide {
                        return Err(());
                    }
                }
            }
            b'#' | b'~' => {
                if i == 0 {
                    compat = true;
                    if is_shell && elide {
                        return Err(());
                    }
                }
            }
            b' ' => {
                compat = true;
                if is_shell && elide {
                    return Err(());
                }
            }
            b'!' | b'"' | b'$' | b'&' | b'(' | b')' | b'*' | b';' | b'<' | b'=' | b'>' | b'['
            | b'^' | b'`' | b'|' => {
                if is_shell && elide {
                    return Err(());
                }
            }
            b'\'' => {
                q.encountered_single_quote = true;
                compat = true;
                if is_shell {
                    if elide {
                        return Err(());
                    }
                    pre = Some(b"'\\'");
                    q.pending_shell_escape_end = false;
                }
            }
            b'%'
            | b'+'
            | b','
            | b'-'
            | b'.'
            | b'/'
            | b'0'..=b'9'
            | b'A'..=b'Z'
            | b']'
            | b'_'
            | b'a'..=b'z'
            | b':' => {
                compat = true;
            }
            _ => {
                mb = Some(scan_mb(arg, i, q.unibyte));
            }
        }

        if let Some((m, printable)) = mb {
            compat = printable;
            if 1 < m || (!printable) {
                let ilim = i + m;
                let mut j = i;
                let mut cc = arg[j];
                loop {
                    if !printable {
                        q.start_esc()?;
                        q.store(b'0' + (cc >> 6));
                        q.store(b'0' + ((cc >> 3) & 7));
                        cc = b'0' + (cc & 7);
                    } else if is_right_quote {
                        q.store(b'\\');
                        is_right_quote = false;
                    }
                    if ilim <= j + 1 {
                        break;
                    }
                    q.end_esc();
                    q.store(cc);
                    j += 1;
                    cc = arg[j];
                }
                q.end_esc();
                q.store(cc);
                if !compat {
                    q.all_compat = false;
                }
                i = j + 1;
                continue;
            }
        }

        if !is_right_quote && (!is_shell || elide) && q.qtt_colon && c == b':' {
            q.start_esc()?;
            q.end_esc();
            q.store(b':');
            if !compat {
                q.all_compat = false;
            }
            i += 1;
            continue;
        }

        if let Some(p) = pre {
            for &b in p {
                q.store(b);
            }
        }
        if esc.is_some() {
            q.start_esc()?;
        }
        q.end_esc();
        q.store(esc.unwrap_or(c));
        if !compat {
            q.all_compat = false;
        }
        i += 1;
    }

    if q.out.is_empty() && is_shell && elide {
        return Err(());
    }

    if !elide {
        for &b in quote_string {
            q.store(b);
        }
    }
    Ok(QResult {
        out: q.out,
        pending_end: q.pending_shell_escape_end,
        all_compat: q.all_compat,
        encountered_sq: q.encountered_single_quote,
    })
}

fn quotearg_shell_full(arg: &[u8], qtt_colon: bool) -> Vec<u8> {
    let r = quotearg_pass(arg, false, QStyle::ShellAlways, qtt_colon, false).unwrap_or_default();
    if !r.encountered_sq {
        return r.out;
    }
    if r.all_compat {
        return quotearg_pass(arg, false, QStyle::CQuote, qtt_colon, false)
            .map(|x| x.out)
            .unwrap_or_default();
    }
    quotearg_pass(arg, false, QStyle::ShellAlways, qtt_colon, r.pending_end)
        .map(|x| x.out)
        .unwrap_or_default()
}

/// quotef(): shell-escape quoting with ':' in quote_these_too.
pub fn quotef(name: &[u8]) -> Vec<u8> {
    match quotearg_pass(name, true, QStyle::ShellAlways, true, false) {
        Ok(v) => v.out,
        Err(()) => quotearg_shell_full(name, false),
    }
}

/// quoteaf(): shell_escape_always_quoting_style.
pub fn quoteaf(name: &[u8]) -> Vec<u8> {
    quotearg_shell_full(name, false)
}

/// quote(): locale_quoting_style — always quoted, C-style escapes.
pub fn quote_locale(name: &[u8]) -> Vec<u8> {
    quotearg_pass(name, false, QStyle::Locale, false, false)
        .map(|x| x.out)
        .unwrap_or_default()
}

pub fn errno_text(e: &io::Error) -> Vec<u8> {
    let s = e.to_string();
    match s.rfind(" (os error") {
        Some(i) => s.as_bytes()[..i].to_vec(),
        None => s.into_bytes(),
    }
}

// =====================================================================
// rand-isaac.c — Bob Jenkins ISAAC-64
// =====================================================================

const ISAAC_WORDS: usize = 256;
const ISAAC_BYTES: usize = ISAAC_WORDS * 8;
const ISAAC_HALF: usize = ISAAC_WORDS / 2;

type Word = u64;

#[derive(Clone)]
pub struct IsaacState {
    m: [Word; ISAAC_WORDS],
    a: Word,
    b: Word,
    c: Word,
}

/// `just()` is the identity for 64-bit words (mask covers all bits).
#[inline]
fn ind(m: &[Word; ISAAC_WORDS], x: Word) -> Word {
    m[((x >> 3) & (ISAAC_WORDS as Word - 1)) as usize]
}

impl IsaacState {
    /// isaac_seed: two ISAAC_MIX passes over s->m with the fixed
    /// precomputed a..h constants, then a=b=c=0.
    pub fn seed(&mut self) {
        let mut v = [
            0x647c4677a2884b7c_u64,
            0xb9f8b322c73ac862_u64,
            0x8c0ea5053d4712a0_u64,
            0xb29b2e824a595524_u64,
            0x82f053db8355e0ce_u64,
            0x48fe4a0fa5a09315_u64,
            0xae985bf2cbfc89ed_u64,
            0x98f5704f6c44c0ab_u64,
        ];
        for _ in 0..2 {
            self.mix_pass(&mut v);
        }
        self.a = 0;
        self.b = 0;
        self.c = 0;
    }

    /// ISAAC_MIX with seed == s->m (the only use in isaac_seed).
    /// Reads m[i..i+8] into v[0..8], mixes, stores back — matching the C
    /// ordering (all 8 reads before the 8 stores per block).
    fn mix_pass(&mut self, v: &mut [Word; 8]) {
        let mut i = 0usize;
        while i < ISAAC_WORDS {
            for k in 0..8 {
                v[k] = v[k].wrapping_add(self.m[i + k]);
            }
            // 64-bit mix (a..h == v[0..8])
            v[0] = v[0].wrapping_sub(v[4]);
            v[5] ^= v[7] >> 9;
            v[7] = v[7].wrapping_add(v[0]);
            v[1] = v[1].wrapping_sub(v[5]);
            v[6] ^= v[0].wrapping_shl(9);
            v[0] = v[0].wrapping_add(v[1]);
            v[2] = v[2].wrapping_sub(v[6]);
            v[7] ^= v[1] >> 23;
            v[1] = v[1].wrapping_add(v[2]);
            v[3] = v[3].wrapping_sub(v[7]);
            v[0] ^= v[2].wrapping_shl(15);
            v[2] = v[2].wrapping_add(v[3]);
            v[4] = v[4].wrapping_sub(v[0]);
            v[1] ^= v[3] >> 14;
            v[3] = v[3].wrapping_add(v[4]);
            v[5] = v[5].wrapping_sub(v[1]);
            v[2] ^= v[4].wrapping_shl(20);
            v[4] = v[4].wrapping_add(v[5]);
            v[6] = v[6].wrapping_sub(v[2]);
            v[3] ^= v[5] >> 17;
            v[5] = v[5].wrapping_add(v[6]);
            v[7] = v[7].wrapping_sub(v[3]);
            v[4] ^= v[6].wrapping_shl(14);
            v[6] = v[6].wrapping_add(v[7]);
            self.m[i..i + 8].copy_from_slice(v);
            i += 8;
        }
    }

    pub fn refill(&mut self, result: &mut [Word; ISAAC_WORDS]) {
        let mut a = self.a;
        self.c = self.c.wrapping_add(1);
        let mut b = self.b.wrapping_add(self.c);
        let m = &mut self.m;
        for pass in 0..2 {
            let (start, end, off): (usize, usize, isize) = if pass == 0 {
                (0, ISAAC_HALF, ISAAC_HALF as isize)
            } else {
                (ISAAC_HALF, ISAAC_WORDS, -(ISAAC_HALF as isize))
            };
            let mut g = start;
            while g < end {
                for k in 0..4 {
                    let mix = match k {
                        0 => !(a ^ a.wrapping_shl(21)),
                        1 => a ^ (a >> 5),
                        2 => a ^ a.wrapping_shl(12),
                        _ => a ^ (a >> 33),
                    };
                    let mi = (g as isize + off) as usize;
                    a = mix.wrapping_add(m[mi]);
                    let x = m[g];
                    let y = {
                        let ind1 = ind(m, x);
                        ind1.wrapping_add(a).wrapping_add(b)
                    };
                    m[g] = y;
                    let ind2 = ind(m, y >> 8);
                    b = ind2.wrapping_add(x);
                    result[g] = b;
                    g += 1;
                }
            }
        }
        self.a = a;
        self.b = b;
    }
}

// =====================================================================
// randread.c — random byte source (file stream or ISAAC PRNG)
// =====================================================================

const RANDREAD_BUFFER_SIZE: usize = 2 * ISAAC_BYTES;

struct IsaacBuf {
    buffered: usize,
    state: IsaacState,
    data: [u8; ISAAC_BYTES],
}

enum RandBytes {
    /// s->source != NULL: read bytes from this file.
    File(File),
    /// s->source == NULL: buffered ISAAC output.
    Isaac(Box<IsaacBuf>),
}

pub struct RandReadSource {
    inner: RandBytes,
    /// handler_arg: the --random-source path (for diagnostics), or
    /// "getrandom" for the ISAAC path.
    name: Vec<u8>,
    /// Scratch buffer matching C's union buf.c — only used for the
    /// File arm's fread target in the C layout; reads go straight to
    /// the caller's buffer here.
    _pad: [u8; RANDREAD_BUFFER_SIZE],
}

impl RandReadSource {
    /// randread_new(name, bytes_bound).
    /// `name == None` → getrandom-seeded ISAAC; `Some(path)` → file.
    /// bytes_bound == 0 → ISAAC with zeroed state (never read in
    /// practice; C leaves it uninitialized but no caller consumes it).
    pub fn new(name: Option<&[u8]>, bytes_bound: u64) -> io::Result<Self> {
        if bytes_bound == 0 {
            return Ok(Self {
                inner: RandBytes::Isaac(Box::new(IsaacBuf {
                    buffered: 0,
                    state: IsaacState {
                        m: [0; ISAAC_WORDS],
                        a: 0,
                        b: 0,
                        c: 0,
                    },
                    data: [0; ISAAC_BYTES],
                })),
                name: name.unwrap_or(b"getrandom").to_vec(),
                _pad: [0; RANDREAD_BUFFER_SIZE],
            });
        }
        match name {
            Some(path) => {
                let f = File::open(std::ffi::OsStr::from_bytes(path))?;
                Ok(Self {
                    inner: RandBytes::File(f),
                    name: path.to_vec(),
                    _pad: [0; RANDREAD_BUFFER_SIZE],
                })
            }
            None => {
                let mut st = IsaacState {
                    m: [0; ISAAC_WORDS],
                    a: 0,
                    b: 0,
                    c: 0,
                };
                let n = std::cmp::min(ISAAC_BYTES, bytes_bound as usize);
                // get_nonce fills the first n bytes of state.m.
                let mut raw = [0u8; ISAAC_BYTES];
                crate::ffi::getrandom(&mut raw[..n])?;
                for (i, word) in st.m.iter_mut().enumerate() {
                    let lo = i * 8;
                    if lo >= n {
                        break;
                    }
                    let mut bytes = [0u8; 8];
                    let take = std::cmp::min(8, n - lo);
                    bytes[..take].copy_from_slice(&raw[lo..lo + take]);
                    *word = u64::from_le_bytes(bytes);
                }
                st.seed();
                Ok(Self {
                    inner: RandBytes::Isaac(Box::new(IsaacBuf {
                        buffered: 0,
                        state: st,
                        data: [0; ISAAC_BYTES],
                    })),
                    name: b"getrandom".to_vec(),
                    _pad: [0; RANDREAD_BUFFER_SIZE],
                })
            }
        }
    }

    /// randread(): consume `out.len()` bytes. On EOF or read failure
    /// the C default handler reports `'<name>': end of file` (errno 0)
    /// or `'<name>': read error` (errno set) and exits — surfaced here
    /// as ShufError.
    pub fn read(&mut self, out: &mut [u8]) -> Result<(), ShufError> {
        match &mut self.inner {
            RandBytes::File(f) => {
                let mut done = 0usize;
                while done < out.len() {
                    match f.read(&mut out[done..]) {
                        Ok(0) => {
                            let mut m = quote_locale(&self.name);
                            m.extend_from_slice(b": end of file");
                            return Err(ShufError::plain(m));
                        }
                        Ok(n) => done += n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(e) => {
                            let mut m = quote_locale(&self.name);
                            m.extend_from_slice(b": read error");
                            return Err(ShufError::with_errno(m, &e));
                        }
                    }
                }
                Ok(())
            }
            RandBytes::Isaac(ib) => {
                let mut p = 0usize;
                let mut size = out.len();
                loop {
                    let inbytes = ib.buffered;
                    if size <= inbytes {
                        let start = ISAAC_BYTES - inbytes;
                        out[p..p + size].copy_from_slice(&ib.data[start..start + size]);
                        ib.buffered = inbytes - size;
                        return Ok(());
                    }
                    let start = ISAAC_BYTES - inbytes;
                    out[p..p + inbytes].copy_from_slice(&ib.data[start..]);
                    p += inbytes;
                    size -= inbytes;
                    // refill into data (the aligned fast path in C
                    // produces the identical byte stream)
                    let mut words = [0u64; ISAAC_WORDS];
                    ib.state.refill(&mut words);
                    for (i, w) in words.iter().enumerate() {
                        ib.data[i * 8..i * 8 + 8].copy_from_slice(&w.to_le_bytes());
                    }
                    ib.buffered = ISAAC_BYTES;
                }
            }
        }
    }
}

// =====================================================================
// =====================================================================
// randint.c — uniform random integers in [0, choices)
// =====================================================================

/// Error surfaced from randread's handler (EOF or read failure).
/// The C default handler prints and exits; callers propagate this.
pub type RandResult<T> = Result<T, ShufError>;

pub struct RandIntSource {
    source: RandReadSource,
    randnum: u64,
    randmax: u64,
}

impl RandIntSource {
    /// randint_all_new(name, bytes_bound); Err carries the open or
    /// getrandom failure (io::Error with errno preserved).
    pub fn new(name: Option<&[u8]>, bytes_bound: u64) -> io::Result<Self> {
        Ok(Self {
            source: RandReadSource::new(name, bytes_bound)?,
            randnum: 0,
            randmax: 0,
        })
    }

    /// randint_choose(s, choices) = randint_genmax(s, choices-1).
    /// `choices` must be nonzero.
    pub fn choose(&mut self, choices: u64) -> RandResult<u64> {
        debug_assert!(choices != 0);
        self.genmax(choices.wrapping_sub(1))
    }

    fn genmax(&mut self, genmax: u64) -> RandResult<u64> {
        let choices = genmax.wrapping_add(1);
        loop {
            if self.randmax < genmax {
                // Calculate how many input bytes will be needed, and read
                // the bytes.
                let mut i = 0usize;
                let mut rmax = self.randmax;
                loop {
                    rmax = rmax.wrapping_shl(8).wrapping_add(255);
                    i += 1;
                    if rmax >= genmax {
                        break;
                    }
                }
                let mut buf = [0u8; 8];
                self.source.read(&mut buf[..i])?;

                // Increase RANDMAX by appending random bytes to RANDNUM
                // and UCHAR_MAX to RANDMAX until RANDMAX >= GENMAX.
                let mut i = 0usize;
                loop {
                    self.randnum = self.randnum.wrapping_shl(8).wrapping_add(buf[i] as u64);
                    self.randmax = self.randmax.wrapping_shl(8).wrapping_add(255);
                    i += 1;
                    if self.randmax >= genmax {
                        break;
                    }
                }
            }

            if self.randmax == genmax {
                let r = self.randnum;
                self.randnum = 0;
                self.randmax = 0;
                return Ok(r);
            }

            // GENMAX < RANDMAX: take RANDNUM mod CHOICES, rejecting the
            // unusable tail and retaining its randomness.
            let excess_choices = self.randmax - genmax;
            let unusable_choices = excess_choices % choices;
            let last_usable_choice = self.randmax - unusable_choices;
            let reduced_randnum = self.randnum % choices;

            if self.randnum <= last_usable_choice {
                let r = reduced_randnum;
                self.randnum /= choices;
                self.randmax = excess_choices / choices;
                return Ok(r);
            }

            self.randnum = reduced_randnum;
            self.randmax = unusable_choices - 1;
        }
    }
}

// =====================================================================
// randperm.c — random permutations (dense and sparse)
// =====================================================================

/// randperm_bound(h, n): upper bound on random bytes needed for the
/// first H elements of a permutation of N.
pub fn randperm_bound(h: u64, n: u64) -> u64 {
    let lg_n = if n == 0 {
        0u64 // floor_lg(0) = -1, +1 → 0 (as uintmax_t wraps? no:
             // floor_lg returns -1 int → lg_n = 0)
    } else {
        (63 - n.leading_zeros()) as u64 + 1
    };
    let ar = lg_n.wrapping_mul(h);
    ar.wrapping_add(7) / 8
}

/// swap() for the dense case.
fn swap(v: &mut [usize], i: usize, j: usize) {
    v.swap(i, j);
}

/// sparse_swap(): swap values at positions i,j in a sparse map where
/// absent entries default to the identity. gnulib hash_insert returns
/// the *existing* entry on a duplicate key without overwriting, which
/// matters when i == j (the second insert is dropped). Returns via
/// `v_i` the new value at position i, mirroring `v[i] = v1->val`.
fn sparse_swap(sv: &mut HashMap<usize, usize>, v_i: &mut usize, i: usize, j: usize) {
    let v1 = sv.remove(&i).unwrap_or(i);
    let v2 = sv.remove(&j).unwrap_or(j);
    // C swaps v1->val and v2->val, then inserts v1 (index i) first and
    // v2 (index j) second; a duplicate index keeps the first insert.
    let (nv1, nv2) = (v2, v1);
    sv.entry(i).or_insert(nv1);
    sv.entry(j).or_insert(nv2);
    *v_i = nv1;
}

/// randperm_new(r, h, n): first H elements of a random permutation of
/// N elements. Returns Err on randread failure.
pub fn randperm_new(r: &mut RandIntSource, h: u64, n: u64) -> RandResult<Vec<usize>> {
    match h {
        0 => Ok(Vec::new()),
        1 => Ok(vec![r.choose(n)? as usize]),
        _ => {
            // sparse = (n >= 128*1024) && (n / h >= 32)
            let sparse = n >= 128 * 1024 && n / h >= 32;
            let mut v: Vec<usize> = if sparse {
                Vec::with_capacity(h as usize)
            } else {
                let mut v = Vec::with_capacity(n as usize);
                for i in 0..n {
                    v.push(i as usize);
                }
                v
            };
            let mut sv: Option<HashMap<usize, usize>> = if sparse {
                Some(HashMap::with_capacity((h * 2) as usize))
            } else {
                None
            };
            for i in 0..h as usize {
                let j = i + r.choose(n - i as u64)? as usize;
                if sparse {
                    // v[i] receives the value now at position i
                    let mut slot = 0usize;
                    sparse_swap(sv.as_mut().unwrap(), &mut slot, i, j);
                    // sparse_swap stored v2 (old val at j) under key i;
                    // v[i] = that value. `slot` already holds it.
                    if v.len() <= i {
                        v.push(slot);
                    } else {
                        v[i] = slot;
                    }
                } else {
                    swap(&mut v, i, j);
                }
            }
            if !sparse {
                v.truncate(h as usize);
            }
            Ok(v)
        }
    }
}

// =====================================================================
// shuf.c — input reading, reservoir sampling, output writers
// =====================================================================

/// For reservoir-sampling, allocate the reservoir lines in batches.
const RESERVOIR_LINES_INCREMENT: usize = 1024;

/// reservoir-sampling introduces CPU overhead for small inputs, so only
/// enable it for inputs >= this limit.
const RESERVOIR_MIN_INPUT: i64 = 8192 * 1024;

/// Sentinel for SIZE_MAX / OFF_T_MAX on this platform.
pub const SIZE_MAX: u64 = u64::MAX;
pub const OFF_T_MAX: i64 = i64::MAX;

/// A line buffer for reservoir sampling (gnulib linebuffer).
#[derive(Default)]
struct LineBuf {
    /// Committed line contents (only replaced on a successful read,
    /// like the C linebuffer whose ->length survives a NULL return).
    buf: Vec<u8>,
    /// Read scratch — cleared each call, swapped into `buf` on success.
    scratch: Vec<u8>,
}

impl LineBuf {
    /// readlinebuffer_delim: read one line INCLUDING the delimiter.
    /// A final partial line (EOF before the delimiter) still counts —
    /// C appends the delimiter and returns the line. On EOF with zero
    /// bytes read (or a read error) the previous buffer contents are
    /// left untouched, exactly like the C linebuffer.
    /// Returns Ok(false) on clean EOF before any byte.
    fn read_line<R: Read + ?Sized>(&mut self, r: &mut R, eol: u8) -> io::Result<bool> {
        let tmp = &mut self.scratch;
        tmp.clear();
        let mut byte = [0u8; 1];
        loop {
            match r.read(&mut byte) {
                Ok(0) => {
                    if tmp.is_empty() {
                        return Ok(false);
                    }
                    if tmp.last() != Some(&eol) {
                        tmp.push(eol);
                    }
                    std::mem::swap(&mut self.buf, tmp);
                    return Ok(true);
                }
                Ok(_) => {
                    tmp.push(byte[0]);
                    if byte[0] == eol {
                        std::mem::swap(&mut self.buf, tmp);
                        return Ok(true);
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e),
            }
        }
    }
}

/// Input lines read fully into memory: buffer + (start,end) spans,
/// each span including its terminator.
pub struct InputLines {
    pub buf: Vec<u8>,
    /// (start, end) byte ranges into buf, end exclusive, terminator
    /// included. len == n_lines.
    pub spans: Vec<(usize, usize)>,
}

/// read_input(): read all of `input`, append a trailing EOLBYTE if the
/// data doesn't end with one, and split into lines.
pub fn read_input<R: Read + ?Sized>(input: &mut R, eolbyte: u8) -> io::Result<InputLines> {
    let mut buf = Vec::new();
    input.read_to_end(&mut buf)?;
    let used = buf.len();
    if used > 0 && buf[used - 1] != eolbyte {
        buf.push(eolbyte);
    }
    let lim = buf.len();
    let mut spans = Vec::new();
    let mut p = 0usize;
    while p < lim {
        // next_line: rawmemchr(eol) + 1 — guaranteed to find one
        // because the buffer ends with eolbyte.
        let eol = buf[p..].iter().position(|&b| b == eolbyte).unwrap() + p;
        spans.push((p, eol + 1));
        p = eol + 1;
    }
    Ok(InputLines { buf, spans })
}

/// read_input_reservoir_sampling(): keep up to K permuted-by-chance
/// lines. Returns the reservoir and min(k, n_lines).
fn read_input_reservoir<R: Read + ?Sized>(
    input: &mut R,
    eolbyte: u8,
    k: usize,
    s: &mut RandIntSource,
) -> Result<(Vec<LineBuf>, usize), ShufError> {
    let mut n_lines: u64 = 0;
    let mut n_alloc = k.min(RESERVOIR_LINES_INCREMENT);
    let mut rsrv: Vec<LineBuf> = (0..n_alloc).map(|_| LineBuf::default()).collect();

    // Fill the first K lines, directly into the reservoir.
    let mut got = false;
    while (n_lines as usize) < k {
        match rsrv[n_lines as usize].read_line(input, eolbyte) {
            Ok(true) => {
                got = true;
                n_lines += 1;
                if n_lines as usize >= n_alloc {
                    n_alloc += RESERVOIR_LINES_INCREMENT;
                    rsrv.resize_with(n_alloc, LineBuf::default);
                }
            }
            Ok(false) => break,
            Err(e) => return Err(ShufError::with_errno(b"read error".to_vec(), &e)),
        }
    }

    // last line wasn't null - so there may be more lines to read.
    if got {
        let mut dummy = LineBuf::default();
        // Choose the fate of each next line with decreasing probability.
        loop {
            let j = s.choose(n_lines + 1)?;
            let use_rsrv = (j as usize) < k;
            let target = if use_rsrv {
                &mut rsrv[j as usize]
            } else {
                &mut dummy
            };
            match target.read_line(input, eolbyte) {
                Ok(true) => n_lines += 1,
                Ok(false) => break,
                Err(e) => return Err(ShufError::with_errno(b"read error".to_vec(), &e)),
            }
        }
        if n_lines == 0 {
            return Err(ShufError::errno_value(
                b"too many input lines".to_vec(),
                libc::EOVERFLOW,
            ));
        }
    }
    Ok((rsrv, (k as u64).min(n_lines) as usize))
}

/// write_permuted_output_reservoir()
fn write_permuted_reservoir<W: Write + ?Sized>(
    n_lines: usize,
    lines: &[LineBuf],
    permutation: &[usize],
    out: &mut W,
) -> io::Result<()> {
    for i in 0..n_lines {
        let p = &lines[permutation[i]];
        out.write_all(&p.buf)?;
    }
    Ok(())
}

/// write_permuted_lines()
fn write_permuted_lines<W: Write + ?Sized>(
    input: &InputLines,
    permutation: &[usize],
    out: &mut W,
) -> io::Result<()> {
    for &pi in permutation {
        let (s, e) = input.spans[pi];
        out.write_all(&input.buf[s..e])?;
    }
    Ok(())
}

/// write_permuted_numbers()
fn write_permuted_numbers<W: Write + ?Sized>(
    n: usize,
    lo: u64,
    permutation: &[usize],
    eol: u8,
    out: &mut W,
) -> io::Result<()> {
    let mut w = Vec::with_capacity(24);
    for &pi in permutation.iter().take(n) {
        w.clear();
        w.extend_from_slice((lo + pi as u64).to_string().as_bytes());
        w.push(eol);
        out.write_all(&w)?;
    }
    Ok(())
}

/// write_random_numbers()
fn write_random_numbers<W: Write + ?Sized>(
    s: &mut RandIntSource,
    count: u64,
    lo: u64,
    hi: u64,
    eol: u8,
    out: &mut W,
) -> Result<(), ShufError> {
    let range = hi.wrapping_sub(lo).wrapping_add(1);
    for _ in 0..count {
        let j = lo.wrapping_add(s.choose(range)?);
        out.write_all(j.to_string().as_bytes())
            .and_then(|_| out.write_all(&[eol]))
            .map_err(|e| ShufError::with_errno(b"write error".to_vec(), &e))?;
    }
    Ok(())
}

/// write_random_lines()
fn write_random_lines<W: Write + ?Sized>(
    s: &mut RandIntSource,
    count: u64,
    input: &InputLines,
    n_lines: usize,
    out: &mut W,
) -> Result<(), ShufError> {
    for _ in 0..count {
        let j = s.choose(n_lines as u64)? as usize;
        let (a, b) = input.spans[j];
        out.write_all(&input.buf[a..b])
            .map_err(|e| ShufError::with_errno(b"write error".to_vec(), &e))?;
    }
    Ok(())
}

/// A fatal diagnostic, mirroring error(status, errno, fmt, ...):
/// `msg` is the formatted message (without the program prefix) and
/// `errno` != 0 appends ": <strerror>".
#[derive(Debug)]
pub struct ShufError {
    pub msg: Vec<u8>,
    pub errno: i32,
}

impl ShufError {
    /// error(..., 0, msg): no errno suffix.
    pub fn plain(msg: Vec<u8>) -> Self {
        Self { msg, errno: 0 }
    }
    /// error(..., errno, msg).
    pub fn with_errno(msg: Vec<u8>, e: &io::Error) -> Self {
        Self {
            msg,
            errno: e.raw_os_error().unwrap_or(0),
        }
    }
    /// error(..., errno_value, msg) for non-io errnos (e.g. EOVERFLOW).
    pub fn errno_value(msg: Vec<u8>, errno: i32) -> Self {
        Self { msg, errno }
    }
}

/// Options parsed from argv (validated ranges already applied).
#[derive(Debug, Clone)]
pub struct Options {
    pub echo: bool,
    /// (lo, hi) inclusive; n_lines = hi - lo + 1 (wrapping).
    pub input_range: Option<(u64, u64)>,
    /// head_lines; SIZE_MAX when -n absent.
    pub head_lines: u64,
    pub repeat: bool,
    pub eol: u8,
    /// --random-source path bytes; None → getrandom/ISAAC.
    pub random_source: Option<Vec<u8>>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            echo: false,
            input_range: None,
            head_lines: SIZE_MAX,
            repeat: false,
            eol: b'\n',
            random_source: None,
        }
    }
}

/// The prepared input for run(). File/stdin content is supplied by the
/// caller as a reader plus its size hint (OFF_T_MAX when unknown or
/// non-regular). Echo-mode operands are supplied as `echo_input`
/// (already EOL-terminated per operand).
pub struct Input<'a> {
    /// Reader positioned at start of input (file or stdin), or None
    /// for -i mode / head_lines==0.
    pub reader: Option<&'a mut dyn Read>,
    /// st_size - current offset for regular files, OFF_T_MAX otherwise.
    pub size: i64,
    /// Echo-mode pre-joined input bytes (operand+eol each).
    pub echo_input: Option<Vec<u8>>,
}

// strtol_error bit flags (gnulib xstrtol.h).
pub const LONGINT_INVALID: u8 = 1;
pub const LONGINT_INVALID_SUFFIX_CHAR: u8 = 2;
pub const LONGINT_OVERFLOW: u8 = 4;

/// strtoumax base-10 prefix parse + xstrtol wrapper, returning
/// (value, error_flags, end_offset).
/// `allow_any_suffix` == valid_suffixes == NULL (the -i LO parse):
/// trailing characters are ignored entirely.
/// Otherwise (suffixes ""): any trailing byte → INVALID_SUFFIX_CHAR,
/// possibly OR'd with OVERFLOW.
/// A leading '-' after optional whitespace → INVALID (unsigned type).
pub fn xstrtoumax(s: &[u8], allow_any_suffix: bool) -> (u64, u8, usize) {
    // skip isspace (C locale)
    let mut i = 0usize;
    while i < s.len() && matches!(s[i], b' ' | b'\t' | b'\n' | 0x0b | 0x0c | b'\r') {
        i += 1;
    }
    if i < s.len() && s[i] == b'-' {
        return (0, LONGINT_INVALID, i);
    }
    // optional '+' then digits
    let mut j = i;
    if j < s.len() && s[j] == b'+' {
        j += 1;
    }
    let digit_start = j;
    let mut val: u64 = 0;
    let mut overflow = false;
    while j < s.len() && s[j].is_ascii_digit() {
        let d = (s[j] - b'0') as u64;
        match val.checked_mul(10).and_then(|v| v.checked_add(d)) {
            Some(v) => val = v,
            None => {
                overflow = true;
                val = u64::MAX;
            }
        }
        j += 1;
    }
    if j == digit_start {
        return (0, LONGINT_INVALID, i);
    }
    let end = j; // offset past the number
    let mut err = if overflow { LONGINT_OVERFLOW } else { 0 };
    if allow_any_suffix {
        return (val, err, end);
    }
    if end < s.len() {
        err |= LONGINT_INVALID_SUFFIX_CHAR;
    }
    (val, err, end)
}

/// input_from_argv(): join operands each followed by eolbyte.
pub fn input_from_argv(operands: &[Vec<u8>], eol: u8) -> Vec<u8> {
    let mut out = Vec::new();
    for op in operands {
        out.extend_from_slice(op);
        out.push(eol);
    }
    out
}

/// run(): the main() engine after option parsing. `input` supplies the
/// byte stream (file/stdin/echo) and its size hint.
/// Returns Err(ShufError) for diagnostics; Ok(()) on success.
pub fn run(opts: &Options, input: &mut Input, out: &mut dyn Write) -> Result<(), ShufError> {
    let mut n_lines: u64;
    let mut line: Option<InputLines> = None;
    let mut reservoir: Option<Vec<LineBuf>> = None;
    let mut use_reservoir_sampling = false;
    let mut permutation: Option<Vec<usize>> = None;
    let head_lines = opts.head_lines;

    // Check invalid usage is done by the caller (main) — it needs the
    // operand list for the "extra operand" diagnostic.

    // Prepare input.
    if head_lines == 0 {
        n_lines = 0;
    } else if opts.echo {
        // echo input supplied via input.echo_input
        let bytes = input.echo_input.take().unwrap_or_default();
        line = Some(
            read_input(&mut &bytes[..], opts.eol)
                .map_err(|e| ShufError::with_errno(b"read error".to_vec(), &e))?,
        );
        n_lines = line.as_ref().unwrap().spans.len() as u64;
    } else if let Some((lo, hi)) = opts.input_range {
        n_lines = hi.wrapping_sub(lo).wrapping_add(1);
        let _ = lo;
    } else {
        let reader = input.reader.as_deref_mut().expect("reader required");
        if opts.repeat || head_lines == SIZE_MAX || input.size <= RESERVOIR_MIN_INPUT {
            line = Some(
                read_input(reader, opts.eol)
                    .map_err(|e| ShufError::with_errno(b"read error".to_vec(), &e))?,
            );
            n_lines = line.as_ref().unwrap().spans.len() as u64;
        } else {
            use_reservoir_sampling = true;
            n_lines = SIZE_MAX; // unknown for now
        }
    }

    // The adjusted head line count; can be less than HEAD_LINES if the
    // input is small and if not repeating.
    let mut ahead_lines = if opts.repeat || head_lines < n_lines {
        head_lines
    } else {
        n_lines
    };

    let bytes_bound = if use_reservoir_sampling || opts.repeat {
        SIZE_MAX
    } else {
        randperm_bound(ahead_lines, n_lines)
    };
    let mut randint_source = RandIntSource::new(opts.random_source.as_deref(), bytes_bound)
        .map_err(|e| rand_open_error(&opts.random_source, &e))?;

    if use_reservoir_sampling {
        let reader = input.reader.as_deref_mut().expect("reader required");
        let (rsrv, kept) =
            read_input_reservoir(reader, opts.eol, ahead_lines as usize, &mut randint_source)?;
        n_lines = kept as u64;
        ahead_lines = n_lines;
        reservoir = Some(rsrv);
    }

    if !opts.repeat {
        permutation = Some(randperm_new(&mut randint_source, ahead_lines, n_lines)?);
    }

    // Generate output according to requested method. Write failures
    // map to write_error() (message "write error" + saved errno).
    let werr = |e: &io::Error| ShufError::with_errno(b"write error".to_vec(), e);
    if opts.repeat {
        if head_lines == 0 {
            return Ok(());
        }
        if n_lines == 0 {
            return Err(ShufError::plain(b"no lines to repeat".to_vec()));
        }
        if let Some((lo, hi)) = opts.input_range {
            write_random_numbers(&mut randint_source, ahead_lines, lo, hi, opts.eol, out)
        } else {
            let inp = line.as_ref().expect("lines required for -r");
            write_random_lines(&mut randint_source, ahead_lines, inp, n_lines as usize, out)
        }
    } else {
        let perm = permutation.as_ref().expect("permutation required");
        if use_reservoir_sampling {
            write_permuted_reservoir(
                n_lines as usize,
                reservoir.as_ref().expect("reservoir"),
                perm,
                out,
            )
            .map_err(|e| werr(&e))
        } else if let Some((lo, _)) = opts.input_range {
            write_permuted_numbers(ahead_lines as usize, lo, perm, opts.eol, out)
                .map_err(|e| werr(&e))
        } else {
            match line.as_ref() {
                Some(inp) => write_permuted_lines(inp, perm, out).map_err(|e| werr(&e)),
                // head_lines == 0: empty permutation, C never
                // dereferences the null line pointer.
                None => Ok(()),
            }
        }
    }
}

/// randint_all_new failure: error(EXIT_FAILURE, errno, "%s",
/// quotef(random_source ?: "getrandom")).
fn rand_open_error(random_source: &Option<Vec<u8>>, e: &io::Error) -> ShufError {
    let name = random_source
        .clone()
        .unwrap_or_else(|| b"getrandom".to_vec());
    ShufError::with_errno(quotef(&name), e)
}
