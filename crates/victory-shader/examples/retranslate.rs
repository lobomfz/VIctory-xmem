//! Translates saved shader containers offline, set up as a game session sets
//! the translator up, and compares each translation byte for byte with a
//! reference. It also times each one. Use it to see which shaders a translator
//! change alters, and by how much it changes translation time, without running
//! the game.
//!
//! The inputs are `.cdxil` files, or directories that hold them (not
//! recursive). A session run with `VICTORY_SHADER_SAVE=<dir>` writes each
//! shader there as `<hash>.<stage>.cdxil` (what the title gave). Beside it,
//! that session writes `<hash>.<stage>.dxil` (what the session translated it
//! to), which is the default reference.
//!
//! ```text
//! cargo run --release -p victory-shader --example retranslate -- [OPTIONS] FILE_OR_DIR...
//!
//!   --out DIR       write each translation to DIR/<stem>.dxil (outside the source tree)
//!   --ref DIR       compare with DIR/<stem>.dxil instead of the .dxil beside each .cdxil
//!   --repeat N      translate each container N times: report the fastest, and flag a
//!                   translation that is not the same every time (default 1)
//!   --card-tests    as on a host with the ray-tracing node test by the card's own
//!                   instruction (the session logs whether it had it)
//!   --generic       as on a host that is not an AMD RDNA card with waves of 32 and 64
//!   --list          a line for every container, not only those that differ or fail
//! ```
//!
//! The view heap is set up as on a host that has the full heap (2^21 views),
//! with the title's view records and their integer twins read on the card.
//! The translator's own switches (`VICTORY_*` in the environment) apply as
//! they do in the game, so set the ones the session had. Everything written is
//! game-derived and must stay outside the source tree (rule #1).
//!
//! Exit status: 0 when nothing differs, fails or is unstable; 1 otherwise; 2 for a usage or
//! file error.

use std::path::{Path, PathBuf};
use std::time::Instant;

const USAGE: &str = "usage: retranslate [--out DIR] [--ref DIR] [--repeat N] [--card-tests] \
                     [--generic] [--list] FILE_OR_DIR...";

#[derive(Debug, Default, PartialEq)]
struct Options {
    out: Option<PathBuf>,
    reference: Option<PathBuf>,
    repeat: u32,
    card_tests: bool,
    generic: bool,
    list: bool,
    inputs: Vec<PathBuf>,
}

fn parse(args: impl IntoIterator<Item = String>) -> Result<Options, String> {
    let mut o = Options {
        repeat: 1,
        ..Options::default()
    };
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--out" => o.out = Some(value("--out")?.into()),
            "--ref" => o.reference = Some(value("--ref")?.into()),
            "--repeat" => {
                o.repeat = value("--repeat")?
                    .parse()
                    .ok()
                    .filter(|&n| n > 0)
                    .ok_or("--repeat needs a count of 1 or more")?;
            }
            "--card-tests" => o.card_tests = true,
            "--generic" => o.generic = true,
            "--list" => o.list = true,
            flag if flag.starts_with("--") => return Err(format!("unknown option {flag}")),
            _ => o.inputs.push(arg.into()),
        }
    }
    if o.inputs.is_empty() {
        return Err("no containers given".into());
    }
    Ok(o)
}

/// The containers to translate: the files given, and the `.cdxil` files in
/// the directories given, each directory's in name order.
fn containers(inputs: &[PathBuf]) -> Result<Vec<PathBuf>, String> {
    let mut found = Vec::new();
    for input in inputs {
        if input.is_dir() {
            let entries =
                std::fs::read_dir(input).map_err(|e| format!("{}: {e}", input.display()))?;
            let mut here: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().is_some_and(|x| x == "cdxil"))
                .collect();
            here.sort();
            found.extend(here);
        } else if input.is_file() {
            found.push(input.clone());
        } else {
            return Err(format!("{}: no such file or directory", input.display()));
        }
    }
    Ok(found)
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Same,
    Differs,
    /// No reference to compare with.
    Unchecked,
    /// Translating the same container again gave other bytes.
    Unstable,
    Fails(String),
}

#[derive(Debug)]
struct Outcome {
    stem: String,
    verdict: Verdict,
    bytes: usize,
    /// The fastest of the repeats.
    ms: f64,
}

fn retranslate(
    path: &Path,
    o: &Options,
    translate: &dyn Fn(&[u8]) -> Result<Vec<u8>, String>,
) -> Result<Outcome, String> {
    let container = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let name = path
        .file_name()
        .map_or_else(String::new, |n| n.to_string_lossy().into_owned());
    let stem = name.strip_suffix(".cdxil").unwrap_or(&name).to_owned();
    let mut first: Option<Result<Vec<u8>, String>> = None;
    let mut ms = f64::INFINITY;
    let mut unstable = false;
    for _ in 0..o.repeat {
        let t0 = Instant::now();
        let done = translate(&container);
        ms = ms.min(t0.elapsed().as_secs_f64() * 1e3);
        match &first {
            None => first = Some(done),
            Some(was) => unstable |= *was != done,
        }
    }
    let dxil = match first.expect("at least one repeat") {
        Ok(dxil) => dxil,
        Err(e) => {
            return Ok(Outcome {
                stem,
                verdict: Verdict::Fails(e),
                bytes: 0,
                ms,
            });
        }
    };
    if let Some(out) = &o.out {
        let file = out.join(format!("{stem}.dxil"));
        std::fs::write(&file, &dxil).map_err(|e| format!("{}: {e}", file.display()))?;
    }
    let reference = match &o.reference {
        Some(dir) => dir.join(format!("{stem}.dxil")),
        None => path.with_file_name(format!("{stem}.dxil")),
    };
    let verdict = if unstable {
        Verdict::Unstable
    } else {
        match std::fs::read(&reference) {
            Ok(r) if r == dxil => Verdict::Same,
            Ok(_) => Verdict::Differs,
            Err(_) => Verdict::Unchecked,
        }
    };
    Ok(Outcome {
        stem,
        verdict,
        bytes: dxil.len(),
        ms,
    })
}

fn line(r: &Outcome) -> String {
    match &r.verdict {
        Verdict::Fails(e) => format!("{} fails ({:.2} ms): {e}", r.stem, r.ms),
        v => {
            let word = match v {
                Verdict::Same => "same",
                Verdict::Differs => "DIFFERS",
                Verdict::Unchecked => "unchecked",
                Verdict::Unstable => "UNSTABLE",
                Verdict::Fails(_) => unreachable!(),
            };
            format!("{} {word} {} bytes {:.2} ms", r.stem, r.bytes, r.ms)
        }
    }
}

/// The closing lines, and whether the run is clean (nothing differs, fails
/// or is unstable).
fn summary(outcomes: &[Outcome]) -> (String, bool) {
    let count = |f: fn(&Verdict) -> bool| outcomes.iter().filter(|r| f(&r.verdict)).count();
    let same = count(|v| *v == Verdict::Same);
    let differs = count(|v| *v == Verdict::Differs);
    let unchecked = count(|v| *v == Verdict::Unchecked);
    let unstable = count(|v| *v == Verdict::Unstable);
    let fails = count(|v| matches!(v, Verdict::Fails(_)));
    let mut times: Vec<&Outcome> = outcomes
        .iter()
        .filter(|r| !matches!(r.verdict, Verdict::Fails(_)))
        .collect();
    times.sort_by(|a, b| a.ms.total_cmp(&b.ms));
    let mut text = format!(
        "{} containers: {same} same, {differs} differ, {unchecked} unchecked, {unstable} unstable, {fails} fail",
        outcomes.len()
    );
    if let Some(slowest) = times.last() {
        let total: f64 = times.iter().map(|r| r.ms).sum();
        let median = times[times.len() / 2].ms;
        text += &format!(
            "\ntranslation: {total:.1} ms in all, median {median:.2} ms, slowest {:.2} ms ({})",
            slowest.ms, slowest.stem
        );
    }
    (text, differs + unstable + fails == 0)
}

/// Sets the translator up as a game session does (`host.rs`, `descriptor/host.rs` in
/// victory-gpu, on a host with the full view heap).
fn set_up(o: &Options) {
    use victory_shader::emit;
    if !o.generic {
        emit::set_host_max_wave(64);
        emit::set_host_rdna(true);
    }
    emit::set_host_bvh(o.card_tests);
    let views = 1u32 << 21;
    emit::set_view_heap_limit(views - 1);
    emit::set_records(views - 1 - (2 * emit::RECORDS_CHUNKS + 2));
    emit::set_record_twins(emit::RECORD_TWINS);
}

fn run(o: &Options, translate: &dyn Fn(&[u8]) -> Result<Vec<u8>, String>) -> Result<bool, String> {
    if let Some(out) = &o.out {
        victory_core::ensure_outside_repo(out).map_err(|e| e.to_string())?;
        std::fs::create_dir_all(out).map_err(|e| format!("{}: {e}", out.display()))?;
    }
    let files = containers(&o.inputs)?;
    let mut outcomes = Vec::with_capacity(files.len());
    for file in &files {
        let r = retranslate(file, o, translate)?;
        if o.list || !matches!(r.verdict, Verdict::Same | Verdict::Unchecked) {
            println!("{}", line(&r));
        }
        outcomes.push(r);
    }
    let (text, clean) = summary(&outcomes);
    println!("{text}");
    Ok(clean)
}

fn main() {
    let o = match parse(std::env::args().skip(1)) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("{e}\n{USAGE}");
            std::process::exit(2);
        }
    };
    set_up(&o);
    let translate = |c: &[u8]| {
        victory_shader::emit::translate(c)
            .map(|s| s.dxil)
            .map_err(|e| e.to_string())
    };
    match run(&o, &translate) {
        Ok(clean) => std::process::exit(if clean { 0 } else { 1 }),
        Err(e) => {
            eprintln!("{e}");
            std::process::exit(2);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    fn args(s: &str) -> Vec<String> {
        s.split_whitespace().map(String::from).collect()
    }

    /// A stand-in translator: the container's bytes reversed.
    fn reverse(c: &[u8]) -> Result<Vec<u8>, String> {
        Ok(c.iter().rev().copied().collect())
    }

    fn put(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    #[test]
    fn options_default_to_one_quiet_run_as_on_an_rdna_host() {
        let o = parse(args("a.cdxil")).unwrap();
        assert_eq!(
            o,
            Options {
                repeat: 1,
                inputs: vec!["a.cdxil".into()],
                ..Options::default()
            }
        );
        let o = parse(args(
            "--out o --ref r --repeat 5 --card-tests --generic --list a b",
        ))
        .unwrap();
        assert_eq!(o.out, Some("o".into()));
        assert_eq!(o.reference, Some("r".into()));
        assert_eq!(o.repeat, 5);
        assert!(o.card_tests && o.generic && o.list);
        assert_eq!(o.inputs, vec![PathBuf::from("a"), PathBuf::from("b")]);
    }

    #[test]
    fn bad_options_are_refused() {
        for bad in ["", "--out", "--repeat 0 a", "--repeat x a", "--fast a"] {
            assert!(parse(args(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn directories_give_their_containers_in_name_order() {
        let d = tempfile::tempdir().unwrap();
        put(d.path(), "b.cs.cdxil", b"b");
        put(d.path(), "a.ps.cdxil", b"a");
        put(d.path(), "a.ps.dxil", b"x");
        std::fs::create_dir(d.path().join("sub.cdxil")).unwrap();
        let lone = put(d.path(), "lone.bin", b"l");
        let found = containers(&[d.path().to_path_buf(), lone.clone()]).unwrap();
        assert_eq!(
            found,
            vec![
                d.path().join("a.ps.cdxil"),
                d.path().join("b.cs.cdxil"),
                lone
            ]
        );
        assert!(containers(&[d.path().join("missing")]).is_err());
    }

    #[test]
    fn a_translation_is_compared_with_the_one_saved_beside_it() {
        let d = tempfile::tempdir().unwrap();
        let o = Options {
            repeat: 1,
            ..Options::default()
        };
        let same = put(d.path(), "1.ps.cdxil", b"abc");
        put(d.path(), "1.ps.dxil", b"cba");
        let differs = put(d.path(), "2.ps.cdxil", b"abc");
        put(d.path(), "2.ps.dxil", b"abc");
        let unchecked = put(d.path(), "3.ps.cdxil", b"abc");
        let got = |p: &Path| retranslate(p, &o, &reverse).unwrap();
        assert_eq!(got(&same).verdict, Verdict::Same);
        assert_eq!(got(&same).stem, "1.ps");
        assert_eq!(got(&same).bytes, 3);
        assert_eq!(got(&differs).verdict, Verdict::Differs);
        assert_eq!(got(&unchecked).verdict, Verdict::Unchecked);
    }

    #[test]
    fn a_reference_directory_is_used_instead_and_translations_are_written_out() {
        let d = tempfile::tempdir().unwrap();
        let reference = tempfile::tempdir().unwrap();
        let out = tempfile::tempdir().unwrap();
        let c = put(d.path(), "1.cs.cdxil", b"xyz");
        put(d.path(), "1.cs.dxil", b"wrong");
        put(reference.path(), "1.cs.dxil", b"zyx");
        let o = Options {
            repeat: 1,
            reference: Some(reference.path().into()),
            out: Some(out.path().into()),
            ..Options::default()
        };
        assert_eq!(
            retranslate(&c, &o, &reverse).unwrap().verdict,
            Verdict::Same
        );
        assert_eq!(std::fs::read(out.path().join("1.cs.dxil")).unwrap(), b"zyx");
    }

    #[test]
    fn a_translation_that_changes_between_repeats_is_unstable() {
        let d = tempfile::tempdir().unwrap();
        let c = put(d.path(), "1.ps.cdxil", b"abc");
        put(d.path(), "1.ps.dxil", b"cba");
        let calls = Cell::new(0u8);
        let drifting = |b: &[u8]| {
            calls.set(calls.get() + 1);
            let mut v = reverse(b)?;
            v.push(calls.get());
            Ok(v)
        };
        let o = Options {
            repeat: 3,
            ..Options::default()
        };
        assert_eq!(
            retranslate(&c, &o, &drifting).unwrap().verdict,
            Verdict::Unstable
        );
        assert_eq!(calls.get(), 3);
        let once = Options {
            repeat: 1,
            ..Options::default()
        };
        assert_ne!(
            retranslate(&c, &once, &drifting).unwrap().verdict,
            Verdict::Unstable
        );
    }

    #[test]
    fn the_run_is_clean_only_when_nothing_differs_fails_or_is_unstable() {
        let r = |stem: &str, verdict, ms| Outcome {
            stem: stem.into(),
            verdict,
            bytes: 1,
            ms,
        };
        let (text, clean) = summary(&[
            r("a", Verdict::Same, 1.0),
            r("b", Verdict::Unchecked, 3.0),
            r("c", Verdict::Same, 2.0),
        ]);
        assert!(clean);
        assert!(
            text.starts_with("3 containers: 2 same, 0 differ, 1 unchecked, 0 unstable, 0 fail")
        );
        assert!(
            text.contains("6.0 ms in all, median 2.00 ms, slowest 3.00 ms (b)"),
            "{text}"
        );
        for bad in [
            Verdict::Differs,
            Verdict::Unstable,
            Verdict::Fails("no".into()),
        ] {
            assert!(!summary(&[r("a", Verdict::Same, 1.0), r("x", bad, 1.0)]).1);
        }
        assert_eq!(
            summary(&[]).0,
            "0 containers: 0 same, 0 differ, 0 unchecked, 0 unstable, 0 fail"
        );
    }

    #[test]
    fn the_translator_reports_bytes_that_are_no_container_as_a_failure() {
        let d = tempfile::tempdir().unwrap();
        let c = put(d.path(), "junk.cdxil", b"not a shader container");
        let translate = |c: &[u8]| {
            victory_shader::emit::translate(c)
                .map(|s| s.dxil)
                .map_err(|e| e.to_string())
        };
        let o = Options {
            repeat: 2,
            ..Options::default()
        };
        let r = retranslate(&c, &o, &translate).unwrap();
        assert!(matches!(r.verdict, Verdict::Fails(_)), "{r:?}");
        assert!(line(&r).starts_with("junk fails"));
        assert!(!summary(&[r]).1);
    }

    #[test]
    fn translations_are_not_written_into_the_source_tree() {
        // A tree of its own, known by the marker file every VIctory source tree has at its root.
        let tree = tempfile::tempdir().unwrap();
        put(tree.path(), ".victory-root", b"");
        let inside = tree.path().join("retranslate-out");
        let o = Options {
            repeat: 1,
            out: Some(inside.clone()),
            inputs: vec![inside.clone()],
            ..Options::default()
        };
        assert!(run(&o, &reverse).unwrap_err().contains("source tree"));
        assert!(!inside.exists());
    }
}
