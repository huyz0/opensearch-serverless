use super::*;

fn named<'a>(lo: u16, hi: u16, target: &'a str, run: &'a str) -> Named<'a> {
    Named {
        lo,
        hi,
        source: "a",
        target,
        run,
    }
}

#[test]
fn a_span_opens_once_and_a_second_run_takes_it_over() {
    let mut open = Vec::new();
    assert_eq!(
        take(&mut open, &named(0, 99, "b", "r1"), 7, 100),
        Ok((0, true))
    );
    assert_eq!(open[0].id(), "0-99-b-7-100");
    // The same span and target: taken over, the start kept.
    assert_eq!(
        take(&mut open, &named(0, 99, "b", "r2"), 9, 200),
        Ok((0, false))
    );
    assert_eq!((open[0].run.as_str(), open[0].start_epoch), ("r2", 7));
    // The run it was taken from is refused at its next step.
    assert_eq!(
        step(&mut open, "0-99-b-7-100", "r1", Step::Frozen, 9, 300),
        Err(Refusal::Taken("r2".into()))
    );
    // Overlapping spans, or the same span to another target, are refused;
    // a span apart opens beside it.
    for (lo, hi, target) in [(50, 150, "b"), (0, 99, "c"), (99, 99, "b")] {
        assert_eq!(
            take(&mut open, &named(lo, hi, target, "r3"), 9, 300),
            Err(Refusal::Overlaps("0-99-b-7-100".into()))
        );
    }
    assert_eq!(
        take(&mut open, &named(100, 199, "c", "r3"), 9, 300),
        Ok((1, true))
    );
    assert_eq!(
        take(&mut open, &named(0, 1, "b", ""), 9, 300),
        Err(Refusal::BadRun)
    );
}

#[test]
fn steps_only_go_forward_and_an_ended_move_leaves_the_open_ones() {
    let mut open = Vec::new();
    take(&mut open, &named(0, 99, "b", "r"), 7, 100).unwrap();
    let id = "0-99-b-7-100";
    assert_eq!(
        step(&mut open, id, "r", Step::Flipped, 8, 150),
        Err(Refusal::Order(Step::Moving, Step::Flipped))
    );
    let frozen = step(&mut open, id, "r", Step::Frozen, 8, 200).unwrap();
    assert_eq!(frozen.frozen_ms, Some(200));
    // Asked again (a lost answer): kept as it was.
    let again = step(&mut open, id, "r", Step::Frozen, 9, 250).unwrap();
    assert_eq!(again.frozen_ms, Some(200));
    let flipped = step(&mut open, id, "r", Step::Flipped, 10, 300).unwrap();
    assert_eq!((flipped.flip_epoch, flipped.flip_ms), (Some(10), Some(300)));
    // A flipped move is never called off, and never goes back.
    for back in [Step::CallingOff, Step::Moving, Step::Frozen] {
        assert_eq!(
            step(&mut open, id, "r", back, 10, 300),
            Err(Refusal::Order(Step::Flipped, back))
        );
    }
    let ended = step(&mut open, id, "r", Step::Retired, 10, 400).unwrap();
    assert_eq!((ended.step, ended.ended_ms), (Step::Retired, Some(400)));
    // Ended, it stays until its record is written; asked again, the same.
    assert_eq!(
        step(&mut open, id, "r", Step::Retired, 11, 500),
        Ok(ended.clone())
    );
    assert_eq!(take_ended(&mut open), vec![ended]);
    assert!(open.is_empty());
    assert_eq!(
        step(&mut open, id, "r", Step::Retired, 10, 400),
        Err(Refusal::NotOpen)
    );
}

#[test]
fn a_move_called_off_ends_and_frees_its_span() {
    let mut open = Vec::new();
    take(&mut open, &named(0, 99, "b", "r"), 7, 100).unwrap();
    step(&mut open, "0-99-b-7-100", "r", Step::Frozen, 8, 150).unwrap();
    step(&mut open, "0-99-b-7-100", "r", Step::CallingOff, 8, 200).unwrap();
    assert_eq!(
        step(&mut open, "0-99-b-7-100", "r", Step::Frozen, 8, 200),
        Err(Refusal::Order(Step::CallingOff, Step::Frozen))
    );
    step(&mut open, "0-99-b-7-100", "r", Step::CalledOff, 8, 250).unwrap();
    // An ended move left in the register holds no slot.
    assert_eq!(
        take(&mut open, &named(0, 99, "c", "s"), 9, 300),
        Ok((1, true))
    );
    assert_eq!(take_ended(&mut open).len(), 1);
    // Opened again at the same epoch, a move is another one.
    take(&mut open, &named(200, 299, "b", "r"), 7, 100).unwrap();
    let again = take(&mut open, &named(300, 399, "b", "r"), 7, 101)
        .unwrap()
        .0;
    assert_ne!(open[again].id(), open[again - 1].id());
}

#[test]
fn a_move_being_called_off_follows_a_flip_the_map_shows() {
    let mut open = Vec::new();
    take(&mut open, &named(0, 99, "b", "r"), 7, 100).unwrap();
    step(&mut open, "0-99-b-7-100", "r", Step::CallingOff, 8, 150).unwrap();
    let flipped = step(&mut open, "0-99-b-7-100", "r", Step::Flipped, 9, 200).unwrap();
    assert_eq!(flipped.step, Step::Flipped);
}

#[test]
fn the_open_register_reads_back_as_written_and_fits_its_bound() {
    let mut open = Vec::new();
    for i in 0..MAX_OPEN {
        let lo = u16::try_from(i * 256).unwrap();
        let run = "r".repeat(MAX_RUN_BYTES);
        take(
            &mut open,
            &named(lo, lo + 255, "cluster-target", &run),
            1 << 52,
            1 << 52,
        )
        .unwrap();
        let last = open.last_mut().unwrap();
        last.step = Step::Retiring;
        (last.frozen_ms, last.flip_epoch, last.flip_ms) = (Some(1), Some(2), Some(3));
        // A posted list at its longest, read back as written.
        last.names = Manifest {
            parts: u32::MAX,
            done: true,
        };
    }
    assert_eq!(
        take(&mut open, &named(16_383, 16_383, "b", "r"), 1, 1),
        Err(Refusal::Full)
    );
    let text = open_json(&open);
    assert!(text.len() <= MAX_OPEN_BYTES, "{}", text.len());
    assert_eq!(parse_open(text.as_bytes()).unwrap(), open);
    let one = Entry::parse(open[0].to_json().as_bytes()).unwrap();
    assert_eq!(one, open[0]);
    assert!(parse_open(b"{}").is_err());
    assert!(Entry::parse(br#"{"lo":1}"#).is_err());
}

#[test]
fn a_retire_checkpoints_only_its_own_retiring_move_and_the_progress_reads_back() {
    let mut open = Vec::new();
    take(&mut open, &named(0, 99, "b", "r1"), 7, 100).unwrap();
    let id = "0-99-b-7-100";
    let mut progress = Progress {
        cursor: Some("tenant-9_x".into()),
        retired: 3,
        ..Progress::default()
    };
    for name in ["tenant-1_\"q\"", "tenant-2_y"] {
        progress.leave(name);
    }
    // Not retiring yet, or another run's: refused.
    assert_eq!(
        checkpoint(&mut open, id, "r1", &progress),
        Err(Refusal::Order(Step::Moving, Step::Retiring))
    );
    for next in [Step::Frozen, Step::Flipped, Step::Retiring] {
        step(&mut open, id, "r1", next, 9, 300).unwrap();
    }
    assert_eq!(
        checkpoint(&mut open, id, "r2", &progress),
        Err(Refusal::Taken("r1".into()))
    );
    let written = checkpoint(&mut open, id, "r1", &progress).unwrap();
    assert_eq!(written.retire, progress);
    // The entry and the register read back as written, progress and all.
    let read = Entry::parse(written.to_json().as_bytes()).unwrap();
    assert_eq!(read, written);
    assert_eq!(parse_open(open_json(&open).as_bytes()).unwrap(), open);
    // Retired, the progress stays with the ended entry.
    let ended = step(&mut open, id, "r1", Step::Retired, 9, 400).unwrap();
    assert_eq!(ended.retire.left_names, ["tenant-1_\"q\"", "tenant-2_y"]);
}

#[test]
fn left_names_stop_at_their_bound_and_the_count_goes_on() {
    let mut progress = Progress::default();
    for n in 0..5 {
        progress.leave(&format!("{n}{}", "n".repeat(199)));
    }
    assert_eq!((progress.left, progress.left_names.len()), (5, 2));
    // A name counted again on a resumed pass is kept once.
    let again = progress.left_names[0].clone();
    progress.leave(&again);
    assert_eq!((progress.left, progress.left_names.len()), (6, 2));
    // Escaped bytes count.
    let mut quoted = Progress::default();
    for n in 0..200 {
        quoted.leave(&format!("{n}\""));
    }
    let text: usize = quoted.left_names.iter().map(|n| n.len() + 4).sum();
    assert!(text <= MAX_LEFT_NAMES_BYTES, "{text}");
}

#[test]
fn an_entry_of_a_later_format_is_refused_not_rewritten() {
    let mut open = Vec::new();
    take(&mut open, &named(0, 99, "b", "r1"), 7, 100).unwrap();
    let text = open[0].to_json();
    assert!(text.contains(r#""format":1"#), "{text}");
    let later = text.replace(r#""format":1"#, r#""format":3"#);
    assert!(
        Entry::parse(later.as_bytes())
            .unwrap_err()
            .contains("newer build")
    );
    let register = format!(r#"{{"format":1,"moves":[{later}]}}"#);
    assert!(parse_open(register.as_bytes()).is_err());
    // An entry with no format is the first one.
    let none = text.replace(r#","format":1"#, "");
    assert_eq!(Entry::parse(none.as_bytes()).unwrap(), open[0]);
}

#[test]
fn every_open_move_with_its_worst_progress_fits_the_register() {
    let mut open = Vec::new();
    let (target, run) = ("t".repeat(64), "r".repeat(64));
    let big = u64::MAX >> 11;
    for n in 0..MAX_OPEN {
        let lo = u16::try_from(n * 100).unwrap();
        take(&mut open, &named(lo, lo + 99, &target, &run), big, big).unwrap();
        let id = open[n].id();
        for next in [Step::Frozen, Step::Flipped, Step::Retiring] {
            step(&mut open, &id, &run, next, big, big).unwrap();
        }
        let mut progress = Progress {
            cursor: Some("c".repeat(255)),
            retired: u64::MAX,
            sealed_left: u64::MAX,
            walked: true,
            ..Progress::default()
        };
        for m in 0..100 {
            progress.leave(&format!("{m}{}", "\\".repeat(20)));
        }
        progress.left = u64::MAX;
        checkpoint(&mut open, &id, &run, &progress).unwrap();
        open[n].names = Manifest {
            parts: u32::MAX,
            done: true,
        };
        // Kept: retired with names left, at its longest.
        step(&mut open, &id, &run, Step::Retired, big, big).unwrap();
        assert!(open[n].kept());
    }
    let text = open_json(&open);
    assert!(text.len() <= MAX_OPEN_BYTES, "{}", text.len());
    assert_eq!(parse_open(text.as_bytes()).unwrap(), open);
}

#[test]
fn a_move_retired_with_names_left_stays_open_until_acknowledged() {
    let mut open = Vec::new();
    take(&mut open, &named(0, 99, "b", "r1"), 7, 100).unwrap();
    let id = open[0].id();
    for next in [Step::Frozen, Step::Flipped, Step::Retiring] {
        step(&mut open, &id, "r1", next, 8, 200).unwrap();
    }
    let mut progress = Progress::default();
    progress.leave("tenant-1_alias");
    progress.left = 1;
    checkpoint(&mut open, &id, "r1", &progress).unwrap();
    step(&mut open, &id, "r1", Step::Retired, 8, 300).unwrap();
    assert!(open[0].kept());
    // Kept: not swept, written at a format older builds refuse.
    assert!(take_ended(&mut open).is_empty());
    let text = open[0].to_json();
    assert!(text.contains(r#""format":2"#), "{text}");
    assert_eq!(Entry::parse(text.as_bytes()).unwrap(), open[0]);
    assert_eq!(parse_open(open_json(&open).as_bytes()).unwrap(), open);
    // It holds a place: the register fills, and the refusal names the way out.
    for n in 1..MAX_OPEN {
        let lo = u16::try_from(n * 100).unwrap();
        take(&mut open, &named(lo, lo + 99, "b", "r1"), 7, 100).unwrap();
    }
    let full = take(&mut open, &named(9_000, 9_001, "b", "r1"), 7, 100).unwrap_err();
    assert!(
        full.reason("x").contains(ACKNOWLEDGE),
        "{}",
        full.reason("x")
    );
    // A move retired with nothing left, or with only sealed copies left
    // (it stays retiring), is not kept.
    let mut clean = open[0].clone();
    clean.retire.left = 0;
    assert!(!clean.kept());
    let mut retiring = open[0].clone();
    retiring.step = Step::Retiring;
    assert!(!retiring.kept());
}
