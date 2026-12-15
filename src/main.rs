// SPDX-License-Identifier: GPL-3.0-or-later
//! CLI for the SigmaOS `shuf` port — faithful to GNU coreutils shuf:
//! permuting getopt_long "ei:n:o:rz" + long options, xstrtoumax range
//! parsing, quotef/quote diagnostics, ISAAC/getrandom randomness via
//! --random-source, and SIGPIPE-death emulation.
#![forbid(unsafe_code)]

use sigmaos_shuf::ffi;
use sigmaos_shuf::{input_from_argv, quote_locale, quotef, run, Input, Options};
use std::env;
use std::fs::File;
use std::io::{self, BufWriter, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::process::ExitCode;

/// program_name: argv[0] verbatim (gnulib keeps the full string).
fn prog() -> Vec<u8> {
    env::args_os()
        .next()
        .map(|s| s.as_bytes().to_vec())
        .unwrap_or_else(|| b"shuf".to_vec())
}

const HELP_BODY: &str = "Usage: {p} [OPTION]... [FILE]\n  or:  {p} -e [OPTION]... [ARG]...\n  or:  {p} -i LO-HI [OPTION]...\n\
Write a random permutation of the input lines to standard output.\n\
\n\
With no FILE, or when FILE is -, read standard input.\n\
\n\
Mandatory arguments to long options are mandatory for short options too.\n\
  -e, --echo                treat each ARG as an input line\n\
  -i, --input-range=LO-HI   treat each number LO through HI as an input line\n\
  -n, --head-count=COUNT    output at most COUNT lines\n\
  -o, --output=FILE         write result to FILE instead of standard output\n\
      --random-source=FILE  get random bytes from FILE\n\
  -r, --repeat              output lines can be repeated\n\
  -z, --zero-terminated     line delimiter is NUL, not newline\n\
      --help        display this help and exit\n\
      --version     output version information and exit\n\
\n\
GNU coreutils online help: <https://www.gnu.org/software/coreutils/>\n\
Full documentation <https://www.gnu.org/software/coreutils/shuf>\n\
or available locally via: info '(coreutils) shuf invocation'\n";

fn help_text(p: &[u8]) -> Vec<u8> {
    let p = String::from_utf8_lossy(p);
    HELP_BODY.replace("{p}", &p).into_bytes()
}

fn version() -> &'static str {
    "shuf (GNU coreutils) 9.4\n\
Copyright (C) 2023 Free Software Foundation, Inc.\n\
License GPLv3+: GNU GPL version 3 or later <https://gnu.org/licenses/gpl.html>.\n\
This is free software: you are free to change and redistribute it.\n\
There is NO WARRANTY, to the extent permitted by law.\n\
\n\
Written by Paul Eggert.\n"
}

fn usage_fail(p: &[u8], msg: &[u8]) -> ExitCode {
    let mut e = io::stderr();
    let _ = e.write_all(p);
    let _ = e.write_all(b": ");
    let _ = e.write_all(msg);
    let _ = e.write_all(b"\nTry '");
    let _ = e.write_all(p);
    let _ = e.write_all(b" --help' for more information.\n");
    ExitCode::from(1)
}

/// error(status, errno, fmt): "prog: msg[: strerror]\n" on stderr,
/// exit status.
fn error_exit(p: &[u8], msg: &[u8], errno: i32) -> ExitCode {
    let mut e = io::stderr();
    let _ = e.write_all(p);
    let _ = e.write_all(b": ");
    let _ = e.write_all(msg);
    if errno != 0 {
        let _ = e.write_all(b": ");
        let _ = e.write_all(&sigmaos_shuf::errno_text(&io::Error::from_raw_os_error(
            errno,
        )));
    }
    let _ = e.write_all(b"\n");
    ExitCode::from(1)
}

// ---- getopt_long emulation ----

#[derive(Clone, Copy, PartialEq)]
enum ArgKind {
    None,
    Required,
}

struct LongOpt {
    name: &'static str,
    kind: ArgKind,
    val: i32,
}

// Pseudo option values above CHAR_MAX, like the C enum.
const OPT_RANDOM_SOURCE: i32 = 128;
const OPT_HELP: i32 = 200;
const OPT_VERSION: i32 = 201;
const OPT_E: i32 = b'e' as i32;
const OPT_I: i32 = b'i' as i32;
const OPT_N: i32 = b'n' as i32;
const OPT_O: i32 = b'o' as i32;
const OPT_R: i32 = b'r' as i32;
const OPT_Z: i32 = b'z' as i32;

// Order matches shuf.c's long_opts[] (matters for ambiguous options).
const LONGOPTS: &[LongOpt] = &[
    LongOpt {
        name: "echo",
        kind: ArgKind::None,
        val: b'e' as i32,
    },
    LongOpt {
        name: "input-range",
        kind: ArgKind::Required,
        val: b'i' as i32,
    },
    LongOpt {
        name: "head-count",
        kind: ArgKind::Required,
        val: b'n' as i32,
    },
    LongOpt {
        name: "output",
        kind: ArgKind::Required,
        val: b'o' as i32,
    },
    LongOpt {
        name: "random-source",
        kind: ArgKind::Required,
        val: OPT_RANDOM_SOURCE,
    },
    LongOpt {
        name: "repeat",
        kind: ArgKind::None,
        val: b'r' as i32,
    },
    LongOpt {
        name: "zero-terminated",
        kind: ArgKind::None,
        val: b'z' as i32,
    },
    LongOpt {
        name: "help",
        kind: ArgKind::None,
        val: OPT_HELP,
    },
    LongOpt {
        name: "version",
        kind: ArgKind::None,
        val: OPT_VERSION,
    },
];

const SHORTOPTS: &[u8] = b"ei:n:o:rz";

fn short_takes_arg(c: u8) -> bool {
    let mut i = 0;
    while i < SHORTOPTS.len() {
        if SHORTOPTS[i] == c {
            return SHORTOPTS.get(i + 1) == Some(&b':');
        }
        i += 1;
    }
    false
}

type Ev = (i32, Option<Vec<u8>>);

struct Parser<'a> {
    args: &'a [Vec<u8>],
    i: usize,
    prog: &'a [u8],
}

impl<'a> Parser<'a> {
    fn next_arg(&mut self) -> Option<Vec<u8>> {
        let a = self.args.get(self.i).cloned();
        if a.is_some() {
            self.i += 1;
        }
        a
    }

    fn getopt_err(&self, msg: Vec<u8>) -> ExitCode {
        let mut e = io::stderr();
        let _ = e.write_all(self.prog);
        let _ = e.write_all(b": ");
        let _ = e.write_all(&msg);
        let _ = e.write_all(b"\nTry '");
        let _ = e.write_all(self.prog);
        let _ = e.write_all(b" --help' for more information.\n");
        ExitCode::from(1)
    }

    fn parse_long(&mut self, arg: &[u8]) -> Result<Ev, ExitCode> {
        let body = &arg[2..];
        let eq = body.iter().position(|&b| b == b'=');
        let (name, inline_val) = match eq {
            Some(p) => (&body[..p], Some(body[p + 1..].to_vec())),
            None => (body, None),
        };

        let mut matches: Vec<&LongOpt> = LONGOPTS
            .iter()
            .filter(|o| o.name.as_bytes() == name)
            .collect();
        if matches.is_empty() && !name.is_empty() {
            matches = LONGOPTS
                .iter()
                .filter(|o| o.name.as_bytes().starts_with(name))
                .collect();
        }
        if matches.is_empty() {
            let mut m = b"unrecognized option '--".to_vec();
            m.extend_from_slice(name);
            m.push(b'\'');
            return Err(self.getopt_err(m));
        }
        if matches.len() > 1 {
            let mut m = b"option '--".to_vec();
            m.extend_from_slice(name);
            m.extend_from_slice(b"' is ambiguous; possibilities:");
            for o in &matches {
                m.push(b' ');
                m.extend_from_slice(b"'--");
                m.extend_from_slice(o.name.as_bytes());
                m.push(b'\'');
            }
            return Err(self.getopt_err(m));
        }
        let opt = matches[0];
        match opt.kind {
            ArgKind::None => {
                if inline_val.is_some() {
                    let mut m = b"option '--".to_vec();
                    m.extend_from_slice(opt.name.as_bytes());
                    m.extend_from_slice(b"' doesn't allow an argument");
                    return Err(self.getopt_err(m));
                }
                Ok((opt.val, None))
            }
            ArgKind::Required => {
                if let Some(v) = inline_val {
                    Ok((opt.val, Some(v)))
                } else {
                    match self.next_arg() {
                        Some(v) => Ok((opt.val, Some(v))),
                        None => {
                            let mut m = b"option '--".to_vec();
                            m.extend_from_slice(opt.name.as_bytes());
                            m.extend_from_slice(b"' requires an argument");
                            Err(self.getopt_err(m))
                        }
                    }
                }
            }
        }
    }

    fn parse_shorts(&mut self, arg: &[u8]) -> Result<Vec<Ev>, ExitCode> {
        let mut out = Vec::new();
        let mut j = 1;
        while j < arg.len() {
            let c = arg[j];
            if !SHORTOPTS.contains(&c) {
                let mut m = b"invalid option -- '".to_vec();
                m.push(c);
                m.push(b'\'');
                return Err(self.getopt_err(m));
            }
            if short_takes_arg(c) {
                let val = if j + 1 < arg.len() {
                    arg[j + 1..].to_vec()
                } else {
                    match self.next_arg() {
                        Some(v) => v,
                        None => {
                            let mut m = b"option requires an argument -- '".to_vec();
                            m.push(c);
                            m.push(b'\'');
                            return Err(self.getopt_err(m));
                        }
                    }
                };
                out.push((c as i32, Some(val)));
                return Ok(out);
            }
            out.push((c as i32, None));
            j += 1;
        }
        Ok(out)
    }

    /// GNU getopt permutation: options may follow operands.
    fn parse_all(&mut self) -> Result<(Vec<Ev>, Vec<Vec<u8>>), ExitCode> {
        let mut events = Vec::new();
        let mut operands: Vec<Vec<u8>> = Vec::new();
        let mut end_opts = false;
        while self.i < self.args.len() {
            let arg = self.args[self.i].clone();
            self.i += 1;
            if end_opts {
                operands.push(arg);
                continue;
            }
            if arg == b"--" {
                end_opts = true;
                continue;
            }
            if arg.len() > 2 && arg.starts_with(b"--") {
                events.push(self.parse_long(&arg)?);
            } else if arg.len() > 1 && arg[0] == b'-' {
                events.extend(self.parse_shorts(&arg)?);
            } else {
                operands.push(arg);
            }
        }
        Ok((events, operands))
    }
}

// strtol_error bit flags (gnulib xstrtol.h), mirrored from the lib.
const LONGINT_INVALID: u8 = 1;
const LONGINT_OVERFLOW: u8 = 4;

fn main() -> ExitCode {
    // The C tool dies of SIGPIPE like any normal Unix program.
    ffi::reset_sigpipe();

    let p = prog();
    let args: Vec<Vec<u8>> = env::args_os()
        .skip(1)
        .map(|s| s.as_bytes().to_vec())
        .collect();

    let mut parser = Parser {
        args: &args,
        i: 0,
        prog: &p,
    };
    let (events, operands) = match parser.parse_all() {
        Ok(v) => v,
        Err(code) => return code,
    };

    let mut opts = Options::default();
    let mut input_range_seen = false;
    let mut outfile: Option<Vec<u8>> = None;
    let mut random_source: Option<Vec<u8>> = None;

    for (val, arg) in events {
        match val {
            OPT_E => opts.echo = true,
            OPT_I => {
                let optarg = arg.unwrap_or_default();
                if input_range_seen {
                    return error_exit(&p, b"multiple -i options specified", 0);
                }
                input_range_seen = true;

                // xstrtoumax(optarg, &lo_end, 10, &u, NULL): trailing
                // text is allowed so lo_end lands on the '-'.
                let (lo, mut err, end) = sigmaos_shuf::xstrtoumax(&optarg, true);
                let mut hi = 0u64;
                if err == 0 {
                    if end < optarg.len() && optarg[end] == b'-' {
                        let (h, f2, _) = sigmaos_shuf::xstrtoumax(&optarg[end + 1..], false);
                        err = f2;
                        hi = h;
                    } else {
                        err = LONGINT_INVALID;
                    }
                }
                let n_lines = hi.wrapping_sub(lo).wrapping_add(1);
                // C: invalid iff err != LONGINT_OK or
                // (lo <= hi) == (n_lines == 0).
                if err != 0 || (lo <= hi) == (n_lines == 0) {
                    let mut m = b"invalid input range: ".to_vec();
                    m.extend_from_slice(&quote_locale(&optarg));
                    let errno = if err == LONGINT_OVERFLOW {
                        libc::EOVERFLOW
                    } else {
                        0
                    };
                    return error_exit(&p, &m, errno);
                }
                opts.input_range = Some((lo, hi));
            }
            OPT_N => {
                let optarg = arg.unwrap_or_default();
                let (v, flags, _) = sigmaos_shuf::xstrtoumax(&optarg, false);
                if flags == 0 {
                    opts.head_lines = opts.head_lines.min(v);
                } else if flags != LONGINT_OVERFLOW {
                    let mut m = b"invalid line count: ".to_vec();
                    m.extend_from_slice(&quote_locale(&optarg));
                    return error_exit(&p, &m, 0);
                }
                // pure LONGINT_OVERFLOW: silently ignored (C quirk)
            }
            OPT_O => {
                let optarg = arg.unwrap_or_default();
                if let Some(prev) = &outfile {
                    if prev != &optarg {
                        return error_exit(&p, b"multiple output files specified", 0);
                    }
                }
                outfile = Some(optarg);
            }
            OPT_RANDOM_SOURCE => {
                let optarg = arg.unwrap_or_default();
                if let Some(prev) = &random_source {
                    if prev != &optarg {
                        return error_exit(&p, b"multiple random sources specified", 0);
                    }
                }
                random_source = Some(optarg);
            }
            OPT_R => opts.repeat = true,
            OPT_Z => opts.eol = 0,
            OPT_HELP => {
                let mut o = io::stdout();
                let _ = o.write_all(&help_text(&p));
                return ExitCode::SUCCESS;
            }
            OPT_VERSION => {
                let mut o = io::stdout();
                let _ = o.write_all(version().as_bytes());
                return ExitCode::SUCCESS;
            }
            _ => unreachable!(),
        }
    }
    opts.random_source = random_source;

    // Check invalid usage.
    if opts.echo && opts.input_range.is_some() {
        return usage_fail(&p, b"cannot combine -e and -i options");
    }
    let input_range = opts.input_range.is_some();
    if input_range {
        if !operands.is_empty() {
            let mut m = b"extra operand ".to_vec();
            m.extend_from_slice(&quote_locale(&operands[0]));
            return usage_fail(&p, &m);
        }
    } else if !opts.echo && operands.len() > 1 {
        let mut m = b"extra operand ".to_vec();
        m.extend_from_slice(&quote_locale(&operands[1]));
        return usage_fail(&p, &m);
    }

    // Prepare input.
    let mut input = Input {
        reader: None,
        size: sigmaos_shuf::OFF_T_MAX,
        echo_input: None,
    };
    let mut file_keep: Option<File> = None;
    let mut stdin_keep = io::stdin();

    if opts.head_lines != 0 && !opts.echo && opts.input_range.is_none() {
        // File operand → reopen as the input stream; "-" or none → stdin.
        if operands.len() == 1 && operands[0].as_slice() != b"-" {
            match File::open(std::ffi::OsStr::from_bytes(&operands[0])) {
                Ok(f) => {
                    // input_size(): usable_st_size ? st_size - offset : MAX
                    let md = f.metadata().ok();
                    let ft = md.as_ref().map(|m| m.file_type());
                    let usable = ft.map(|t| t.is_file() || t.is_symlink()).unwrap_or(false);
                    input.size = if usable {
                        md.map(|m| m.len() as i64)
                            .unwrap_or(sigmaos_shuf::OFF_T_MAX)
                    } else {
                        sigmaos_shuf::OFF_T_MAX
                    };
                    file_keep = Some(f);
                }
                Err(e) => {
                    return error_exit(&p, &quotef(&operands[0]), e.raw_os_error().unwrap_or(0));
                }
            }
        } else {
            // stdin: fstat + lseek via ffi
            if let Ok((mode, size, off)) = ffi::fd_stat_offset(0) {
                input.size = if ffi::usable_st_size(mode) {
                    size - off
                } else {
                    sigmaos_shuf::OFF_T_MAX
                };
            }
        }
        if let Some(f) = file_keep.as_mut() {
            input.reader = Some(f as &mut dyn Read);
        } else {
            input.reader = Some(&mut stdin_keep as &mut dyn Read);
        }
    } else if opts.echo {
        input.echo_input = Some(input_from_argv(&operands, opts.eol));
    }

    // Output: -o FILE replaces stdout.
    let stdout = io::stdout();
    let mut out_buf: Box<dyn Write> = match &outfile {
        Some(path) => match File::create(std::ffi::OsStr::from_bytes(path)) {
            Ok(f) => Box::new(BufWriter::with_capacity(8192, f)),
            Err(e) => {
                return error_exit(&p, &quotef(path), e.raw_os_error().unwrap_or(0));
            }
        },
        None => Box::new(BufWriter::with_capacity(8192, stdout.lock())),
    };

    match run(&opts, &mut input, &mut *out_buf) {
        Err(e) => error_exit(&p, &e.msg, e.errno),
        Ok(()) => match out_buf.flush() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => error_exit(&p, b"write error", e.raw_os_error().unwrap_or(0)),
        },
    }
}
