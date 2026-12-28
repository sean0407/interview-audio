//! Whether the times in a long talk stay right, for tests/hour: told from where
//! each sentence is said to begin. Checked here with what the real model wrote,
//! so that it needs no sound and no model.

/// A sentence, and how much later than it began the model says it did.
#[derive(Clone, Debug)]
pub struct Begins {
    pub speaker: &'static str,
    /// The stretch between two changes of language.
    pub block: usize,
    /// Which recording: some words always come later than others, so each is
    /// only compared with itself.
    pub clip: String,
    pub at: f64,
    pub off: f64,
}

/// How far the same recording's beginnings lie apart, in seconds: it depends on
/// what was said before it.
const SPREAD: f64 = 0.1;
/// More than so many times what that explains is no chance.
const SURE: f64 = 4.0;
/// And less than this doesn't matter.
const SMALL: f64 = 0.1;
/// No sentence at all may be further off.
const MOST: f64 = 1.0;

/// The value with half of the weight below it.
fn middle(mut all: Vec<(f64, f64)>) -> Option<f64> {
    all.sort_by(|a, b| a.0.total_cmp(&b.0));
    let half = all.iter().map(|a| a.1).sum::<f64>() / 2.0;
    let mut sum = 0.0;
    all.into_iter().find(|a| { sum += a.1; sum >= half }).map(|a| a.0)
}

/// What chance explains at most, if it averages out over so many.
fn limit(many: f64) -> f64 {
    // The middle one of many varies 1.25 times as much as their mean.
    (SURE * 1.25 * SPREAD / many.sqrt()).max(SMALL)
}

/// How much the times move from the beginning to the end, `length` seconds
/// later, and how much may be chance. None if nothing was said twice.
fn drift(all: &[&Begins], length: f64) -> Option<(f64, f64)> {
    let (mut slopes, mut known) = (vec![], 0.0);
    for (i, a) in all.iter().enumerate() {
        let same: Vec<_> = all.iter().filter(|b| b.speaker == a.speaker && b.clip == a.clip).collect();
        let mean = same.iter().map(|b| b.at).sum::<f64>() / same.len() as f64;
        known += ((a.at - mean) / length).powi(2);
        let later = all[i + 1..].iter().filter(|b| b.speaker == a.speaker && b.clip == a.clip && b.at != a.at);
        slopes.extend(later.map(|b| ((b.off - a.off) / (b.at - a.at) * length, (b.at - a.at).abs())));
    }
    Some((middle(slopes)?, limit(known)))
}

/// How far the times of one stretch are from the same recordings' in all others,
/// and how much may be chance.
fn shift(all: &[&Begins], block: usize) -> Option<(f64, f64)> {
    let (mut moved, mut many) = (vec![], 0.0);
    for a in all.iter().filter(|a| a.block == block) {
        let others: Vec<_> = all.iter().filter(|b| b.block != block && b.speaker == a.speaker && b.clip == a.clip).map(|b| (b.off, 1.0)).collect();
        let n = others.len() as f64;
        if let Some(usual) = middle(others) {
            moved.push((a.off - usual, 1.0));
            many += n / (n + 1.0);
        }
    }
    Some((middle(moved)?, limit(many)))
}

/// What there is to say of the times, and what is wrong with them.
pub fn look(all: &[Begins], length: f64) -> (Vec<String>, Vec<String>) {
    let (mut said, mut wrong) = (vec![], vec![]);
    let mut check = |what: String, found: Option<(f64, f64)>| {
        let Some((moved, limit)) = found else { return };
        let line = format!("times, {what}: {moved:+.2} s, up to {limit:.2} may be chance");
        if moved.abs() > limit {
            wrong.push(line.clone());
        }
        said.push(line);
    };
    let mut speakers: Vec<_> = all.iter().map(|b| b.speaker).collect();
    speakers.sort();
    speakers.dedup();
    let blocks = all.iter().map(|b| b.block + 1).max().unwrap_or(0);
    check("both from beginning to end".into(), drift(&all.iter().collect::<Vec<_>>(), length));
    for speaker in speakers {
        let own: Vec<_> = all.iter().filter(|b| b.speaker == speaker).collect();
        check(format!("{speaker} from beginning to end"), drift(&own, length));
        for block in 0..blocks {
            check(format!("{speaker} in block {block} against the others"), shift(&own, block));
        }
    }
    let far = all.iter().filter(|b| b.off.abs() > MOST);
    wrong.extend(far.map(|b| format!("times: {} at {:.1} s begins {:+.2} s off", b.clip, b.at, b.off)));
    (said, wrong)
}

/// What the real model wrote on 28 December 2026 of the talk in tests/hour, 6
/// and 60 minutes of it, a row for each sentence after a pause: how many
/// minutes, speaker, block, recording, where it begins and how much later it is
/// said to.
fn real(minutes: &str) -> Vec<Begins> {
    let rows = include_str!("data/begins.tsv").lines().map(|l| l.split('\t').collect::<Vec<_>>());
    rows.filter(|r| r[0] == minutes)
        .map(|r| Begins {
            speaker: if r[1] == "Mine" { "Mine" } else { "Theirs" },
            block: r[2].parse().unwrap(),
            clip: r[3].into(),
            at: r[4].parse().unwrap(),
            off: r[5].parse().unwrap(),
        })
        .collect()
}

fn moved(all: &[Begins], by: impl Fn(&Begins) -> f64) -> Vec<Begins> {
    all.iter().map(|b| Begins { off: b.off + by(b), ..b.clone() }).collect()
}

#[test]
fn a_real_talk_has_its_times_right() {
    for (minutes, length, many) in [("6", 360.0, 50), ("60", 3600.0, 450)] {
        let all = real(minutes);
        assert!(all.len() > many, "only {} sentences", all.len());
        let (said, wrong) = look(&all, length);
        assert!(wrong.is_empty(), "{minutes} minutes: {wrong:#?}");
        assert!(said.len() >= 9, "{said:#?}");
    }
}

/// Five sentences of the last minute of six, in the cloud: each was said once
/// before, after other words. Taken alone, their middle one was too far off.
#[test]
fn a_few_sentences_after_other_words_prove_nothing() {
    let one = |block: usize, i: usize, off| Begins { speaker: "Theirs", block, clip: i.to_string(), at: block as f64 * 60.0 + 10.0 * i as f64, off };
    let all: Vec<_> = [-0.09, -0.09, 0.13, 0.18, 0.26].into_iter().enumerate().flat_map(|(i, off)| [one(1, i, 0.0), one(5, i, off)]).collect();
    let (said, wrong) = look(&all, 360.0);
    assert!(said.iter().any(|s| s.contains("block 5") && s.contains("+0.13")), "{said:#?}");
    assert!(wrong.is_empty(), "{wrong:#?}");
}

#[test]
fn times_that_move_in_an_hour_are_found() {
    let all = real("60");
    let found = |what: &str, by: &dyn Fn(&Begins) -> f64| assert!(!look(&moved(&all, by), 3600.0).1.is_empty(), "{what}");
    for far in [0.3, -0.3] {
        found("both, little by little", &|b| far * b.at / 3600.0);
        for who in ["Theirs", "Mine"] {
            found("one, little by little", &|b| if b.speaker == who { far * b.at / 3600.0 } else { 0.0 });
            for block in 0..6 {
                found("a stretch of one", &|b| if b.speaker == who && b.block == block { far } else { 0.0 });
            }
        }
        for block in 0..6 {
            found("a stretch of both", &|b| if b.block == block { far } else { 0.0 });
        }
        for block in 1..6 {
            found("from a change of language on", &|b| if b.block >= block { far } else { 0.0 });
        }
    }
}

#[test]
fn one_sentence_far_off_is_found_in_any_talk() {
    let mut all = real("6");
    all[7].off = -1.1;
    let wrong = look(&all, 360.0).1;
    assert!(wrong.iter().any(|w| w.contains(&all[7].clip)), "{wrong:#?}");
    // It was never written down.
    all[7].off = f64::INFINITY;
    assert!(!look(&all, 360.0).1.is_empty());
}
