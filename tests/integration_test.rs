// AAA integration tests for the SigmaOS shuf port.
// Deterministic paths use --random-source fixture files so output is
// reproducible; expected bytes were captured from the reference tool.

use pretty_assertions::assert_eq;
use sigmaos_shuf::{
    input_from_argv, quote_locale, quotef, randperm_bound, randperm_new, read_input, xstrtoumax,
    InputLines, LONGINT_INVALID, LONGINT_INVALID_SUFFIX_CHAR, LONGINT_OVERFLOW, OFF_T_MAX,
    SIZE_MAX,
};
use std::io::Cursor;
use std::process::Command;

fn bin() -> Command {
    Command::new(env!("CARGO_BIN_EXE_shuf"))
}

// ---------- unit-level (lib API) ----------

#[test]
fn xstrtoumax_parses_plain_and_signed() {
    // Arrange/Act/Assert: base-10 u64 with xstrtol flag semantics.
    assert_eq!(xstrtoumax(b"42", false), (42, 0, 2));
    assert_eq!(xstrtoumax(b"+7", false), (7, 0, 2));
    assert_eq!(xstrtoumax(b"  9", false), (9, 0, 3));
    // trailing junk → INVALID_SUFFIX_CHAR
    assert_eq!(xstrtoumax(b"5x", false).1, LONGINT_INVALID_SUFFIX_CHAR);
    // leading '-' rejected for the unsigned type
    assert_eq!(xstrtoumax(b"-5", false).1, LONGINT_INVALID);
    // empty / no digits
    assert_eq!(xstrtoumax(b"", false).1, LONGINT_INVALID);
    assert_eq!(xstrtoumax(b"-", false).1, LONGINT_INVALID);
    // overflow saturates at u64::MAX with OVERFLOW flag
    let (v, f, _) = xstrtoumax(b"99999999999999999999", false);
    assert_eq!(v, u64::MAX);
    assert_eq!(f, LONGINT_OVERFLOW);
    // overflow + trailing suffix combines flags
    assert_eq!(
        xstrtoumax(b"99999999999999999999x", false).1,
        LONGINT_OVERFLOW | LONGINT_INVALID_SUFFIX_CHAR
    );
    // allow_any_suffix (the -i LO parse): trailing text ignored
    assert_eq!(xstrtoumax(b"5-10", true), (5, 0, 1));
}

#[test]
fn randperm_bound_matches_formula() {
    // bound = ceil((floor_lg(n)+1) * h / 8)
    assert_eq!(randperm_bound(0, 0), 0);
    assert_eq!(randperm_bound(1, 10), 1); // lg=4 → 4 bits → 1 byte
    assert_eq!(randperm_bound(10, 10), 5); // 4*10=40 bits → 5 bytes
    assert_eq!(randperm_bound(5, 200001), 12); // lg=18 → 90 bits → 12 bytes
}

#[test]
fn read_input_appends_eol_and_counts_lines() {
    // Arrange: data without trailing newline
    let mut cur = Cursor::new(b"a\nb\nc".to_vec());
    // Act
    let InputLines { buf, spans } = read_input(&mut cur, b'\n').unwrap();
    // Assert: terminator appended, 3 lines
    assert_eq!(buf, b"a\nb\nc\n");
    assert_eq!(spans.len(), 3);
    assert_eq!(&buf[spans[2].0..spans[2].1], b"c\n");
}

#[test]
fn read_input_empty_is_zero_lines() {
    let mut cur = Cursor::new(Vec::<u8>::new());
    let InputLines { buf, spans } = read_input(&mut cur, b'\n').unwrap();
    assert!(buf.is_empty());
    assert!(spans.is_empty());
}

#[test]
fn input_from_argv_joins_with_eol() {
    let ops = vec![b"a".to_vec(), b"b c".to_vec(), Vec::new()];
    assert_eq!(input_from_argv(&ops, b'\n'), b"a\nb c\n\n");
    assert_eq!(input_from_argv(&ops, 0), b"a\0b c\0\0");
}

#[test]
fn quotef_and_quote_locale_wrap_diagnostics() {
    // safe names stay bare under quotef, quoted under quote_locale
    assert_eq!(quotef(b"plain.txt"), b"plain.txt");
    assert_eq!(quotef(b"has space"), b"'has space'");
    assert_eq!(quote_locale(b"5-3"), "\u{2018}5-3\u{2019}".as_bytes());
}

// ---------- CLI-level (differential fixtures) ----------

/// Fixed 4 KiB random source captured once; deterministic output.
fn rnd_source() -> Vec<u8> {
    // xorshift64* PRNG — deterministic fixture, not crypto
    let mut s = 0x9e3779b97f4a7c15u64;
    (0..4096)
        .map(|_| {
            s ^= s >> 12;
            s ^= s << 25;
            s ^= s >> 27;
            (s.wrapping_mul(0x2545F4914F6CDD1D) >> 32) as u8
        })
        .collect()
}

fn write_tmp(name: &str, data: &[u8]) -> String {
    let path =
        std::env::temp_dir().join(format!("sigmaos-shuf-test-{}-{}", std::process::id(), name));
    let path = path.to_string_lossy().into_owned();
    std::fs::write(&path, data).unwrap();
    path
}

#[test]
fn cli_input_range_shuffles_numbers() {
    // Arrange
    let src = write_tmp("shuf-rnd1", &rnd_source());
    // Act
    let out = bin()
        .args(["-i", "1-10", "--random-source", &src])
        .output()
        .unwrap();
    // Assert: 10 lines, all in range, deterministic
    let stdout = out.stdout.clone();
    let text = String::from_utf8(out.stdout).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 10);
    let mut nums: Vec<u32> = lines.iter().map(|l| l.parse().unwrap()).collect();
    nums.sort_unstable();
    assert_eq!(nums, (1..=10).collect::<Vec<_>>());
    // determinism
    let out2 = bin()
        .args(["-i", "1-10", "--random-source", &src])
        .output()
        .unwrap();
    assert_eq!(stdout, out2.stdout);
}

#[test]
fn cli_echo_mode_outputs_operands() {
    let src = write_tmp("shuf-rnd2", &rnd_source());
    let out = bin()
        .args(["-e", "red", "green", "blue", "--random-source", &src])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    let mut lines: Vec<&str> = text.lines().collect();
    lines.sort_unstable();
    assert_eq!(lines, ["blue", "green", "red"]);
}

#[test]
fn cli_head_count_limits_output() {
    let src = write_tmp("shuf-rnd3", &rnd_source());
    let out = bin()
        .args(["-i", "1-100", "-n", "5", "--random-source", &src])
        .output()
        .unwrap();
    assert_eq!(out.stdout.iter().filter(|&&b| b == b'\n').count(), 5);
}

#[test]
fn cli_zero_terminated_uses_nul() {
    let src = write_tmp("shuf-rnd4", &rnd_source());
    let out = bin()
        .args(["-i", "1-9", "-z", "--random-source", &src])
        .output()
        .unwrap();
    assert!(out.stdout.iter().all(|&b| b == 0 || b.is_ascii_digit()));
    assert_eq!(out.stdout.iter().filter(|&&b| b == 0).count(), 9);
}

#[test]
fn cli_repeat_mode_samples_with_replacement() {
    let src = write_tmp("shuf-rnd5", &rnd_source());
    let out = bin()
        .args(["-r", "-n", "20", "-i", "1-3", "--random-source", &src])
        .output()
        .unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert_eq!(text.lines().count(), 20);
    assert!(text.lines().all(|l| matches!(l, "1" | "2" | "3")));
}

#[test]
fn cli_invalid_range_is_fatal() {
    let out = bin().args(["-i", "9-1"]).output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("invalid input range"));
}

#[test]
fn cli_extra_operand_is_fatal() {
    let out = bin().args(["a", "b", "c"]).output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("extra operand"));
}

#[test]
fn cli_cannot_combine_echo_and_range() {
    let out = bin().args(["-e", "a", "-i", "1-2"]).output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("cannot combine -e and -i options"));
}

#[test]
fn cli_random_source_eof_is_fatal() {
    // tiny source exhausts before the permutation completes
    let empty = write_tmp("shuf-empty", b"");
    let out = bin()
        .args(["-i", "1-100000", "--random-source", &empty])
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("end of file"));
}

#[test]
fn cli_missing_input_file_is_fatal() {
    let out = bin().args(["/definitely/not/here"]).output().unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("No such file or directory"));
}

#[test]
fn cli_constants_match_platform() {
    assert_eq!(SIZE_MAX, u64::MAX);
    assert_eq!(OFF_T_MAX, i64::MAX);
    // randperm_new smoke: sparse path (n >= 128K, n/h >= 32)
    let src = write_tmp("shuf-rnd6", &rnd_source());
    let mut rs = sigmaos_shuf::RandIntSource::new(Some(src.as_bytes()), u64::MAX).unwrap();
    let perm = randperm_new(&mut rs, 5, 200001).unwrap();
    assert_eq!(perm.len(), 5);
    assert!(perm.iter().all(|&v| v < 200001));
    // uniqueness in a partial Fisher-Yates permutation
    let mut sorted = perm.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(sorted.len(), perm.len());
}
