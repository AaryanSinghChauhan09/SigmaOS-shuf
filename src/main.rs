#![forbid(unsafe_code)]
use sigmaos_shuf::shuffled_lines;
use std::env;
use std::fs;
use std::io::{self, Read};
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.iter().any(|a| a == "--help" || a == "--version") {
        println!("Usage: shuf [OPTION]... [FILE]\n       shuf -e [OPTION]... [ARG]...\n       shuf -i LO-HI [OPTION]...\n\nWrite a random permutation of the input lines to standard output.\n\n  -e, --echo                treat each ARG as an input line\n  -i, --input-range=LO-HI   treat numbers LO through HI as input lines\n  -n, --head-count=COUNT    output at most COUNT lines\n  -o, --output=FILE         write result to FILE instead of standard output\n      --random-source=FILE  get random bytes from FILE\n  -r, --random-source       (deprecated)\n  -z, --zero-terminated     line delimiter is NUL, not newline\n      --help        display this help and exit\n      --version     output version information and exit\n\nWith no FILE, or when FILE is -, read standard input.");
        return ExitCode::SUCCESS;
    }
    if args.iter().any(|a| a == "--version") {
        println!("shuf (SigmaOS) 0.1.0");
        return ExitCode::SUCCESS;
    }
    let mut head_count: Option<usize> = None;
    let mut echo_args: Vec<String> = Vec::new();
    let mut input_range: Option<(i64, i64)> = None;
    let mut files: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        match a.as_str() {
            "-e" | "--echo" => {
                echo_args.extend(args[i + 1..].iter().cloned());
                break;
            }
            "-i" | "--input-range" => {
                i += 1;
                if i < args.len() {
                    if let Some((l, h)) = args[i].split_once('-') {
                        input_range = Some((l.parse().unwrap_or(0), h.parse().unwrap_or(0)));
                    }
                }
            }
            "-n" | "--head-count" => {
                i += 1;
                if i < args.len() {
                    head_count = args[i].parse().ok();
                }
            }
            s if s.starts_with("--head-count=") => head_count = s[13..].parse().ok(),
            s if s.starts_with("--input-range=") => {
                if let Some((l, h)) = s[14..].split_once('-') {
                    input_range = Some((l.parse().unwrap_or(0), h.parse().unwrap_or(0)));
                }
            }
            "-o" | "--output" | "--random-source" | "-z" | "--zero-terminated" | "-r" => {
                if a == "-o" || a == "--output" || a == "--random-source" {
                    i += 1;
                }
            }
            s if s.starts_with('-') && s.len() > 1 => {}
            _ => files.push(a.clone()),
        }
        i += 1;
    }
    let lines: Vec<String> = if !echo_args.is_empty() {
        echo_args
    } else if let Some((lo, hi)) = input_range {
        (lo..=hi).map(|n| n.to_string()).collect()
    } else {
        let data = if files.is_empty() {
            let mut d = Vec::new();
            let _ = io::stdin().read_to_end(&mut d);
            d
        } else {
            match fs::read(&files[0]) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("shuf: {}: {}", files[0], e);
                    return ExitCode::from(1);
                }
            }
        };
        String::from_utf8_lossy(&data)
            .lines()
            .map(|l| l.to_string())
            .collect()
    };
    let mut out = shuffled_lines(&lines, None);
    if let Some(n) = head_count {
        out.truncate(n);
    }
    for l in out {
        println!("{l}");
    }
    ExitCode::SUCCESS
}
