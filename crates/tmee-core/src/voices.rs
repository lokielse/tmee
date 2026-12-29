//! Who a speaker sounds like: somebody the user named in another meeting. A name is only ever
//! suggested; the user gives it.

use std::collections::{BTreeMap, HashSet};

use tmee_model::MeetingId;
use tmee_store::{KnownVoice, Library, Voiceprint};

/// How alike two voices have to be for the name of the one to be suggested for the other, as the
/// cosine of their embeddings. With the synthetic voices this was tried on, two recordings of one
/// voice were at 0.9 and more and two voices at 0.57 and less; rooms and telephones are less
/// clear. A wrong suggestion costs a glance and a missing one costs typing a name, so the line is
/// low.
const ALIKE: f32 = 0.5;

/// The cosine of the angle between two embeddings; `None` when they cannot be compared.
fn likeness(a: &[f32], b: &[f32]) -> Option<f32> {
    if a.len() != b.len() {
        return None;
    }
    let (mut dot, mut aa, mut bb) = (0.0f64, 0.0f64, 0.0f64);
    for (&x, &y) in a.iter().zip(b) {
        let (x, y) = (f64::from(x), f64::from(y));
        dot += x * y;
        aa += x * x;
        bb += y * y;
    }
    let cos = dot / (aa * bb).sqrt();
    cos.is_finite().then_some(cos as f32)
}

/// A name for each of the meeting's speakers who has none yet and sounds like one of `known`.
/// `taken`: the names the meeting's speakers have, which nobody else in it is offered. A name is
/// offered to one speaker only, the one who sounds most like it.
pub fn suggest(prints: &[Voiceprint], known: &[KnownVoice], taken: &HashSet<String>) -> BTreeMap<i64, String> {
    let mut alike: Vec<(f32, i64, &str)> = prints
        .iter()
        .filter(|p| p.name.is_none())
        .filter_map(|p| {
            let best = known
                .iter()
                .filter(|k| k.model == p.model && !taken.contains(&k.name))
                .filter_map(|k| Some((likeness(&p.embedding, &k.embedding)?, k.name.as_str())))
                .max_by(|a, b| a.0.total_cmp(&b.0))?;
            (best.0 >= ALIKE).then_some((best.0, p.cluster, best.1))
        })
        .collect();
    alike.sort_by(|a, b| b.0.total_cmp(&a.0).then(a.1.cmp(&b.1)));
    let mut names = BTreeMap::new();
    let mut offered = HashSet::new();
    for (_, cluster, name) in alike {
        if offered.insert(name) {
            names.insert(cluster, name.to_owned());
        }
    }
    names
}

/// The names to suggest for the meeting's speakers, by their number.
pub fn suggested_names(lib: &Library, id: &MeetingId) -> tmee_store::Result<BTreeMap<i64, String>> {
    let prints = lib.voiceprints(id)?;
    if prints.iter().all(|p| p.name.is_some()) {
        return Ok(BTreeMap::new());
    }
    let taken = lib.segments(id)?.into_iter().filter_map(|s| s.speaker.map(|s| s.name)).collect();
    Ok(suggest(&prints, &lib.known_voices(id)?, &taken))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn print(cluster: i64, name: Option<&str>, embedding: &[f32]) -> Voiceprint {
        Voiceprint { cluster, name: name.map(Into::into), model: "m".into(), embedding: embedding.to_vec() }
    }

    fn known(name: &str, embedding: &[f32]) -> KnownVoice {
        KnownVoice { name: name.into(), model: "m".into(), embedding: embedding.to_vec() }
    }

    fn suggested(prints: &[Voiceprint], known: &[KnownVoice]) -> Vec<(i64, String)> {
        suggest(prints, known, &HashSet::new()).into_iter().collect()
    }

    #[test]
    fn likeness_is_the_cosine() {
        assert_eq!(likeness(&[1.0, 0.0], &[3.0, 0.0]), Some(1.0));
        assert_eq!(likeness(&[1.0, 0.0], &[0.0, 2.0]), Some(0.0));
        assert_eq!(likeness(&[1.0, 0.0], &[-1.0, 0.0]), Some(-1.0));
        assert!((likeness(&[1.0, 1.0], &[1.0, 0.0]).unwrap() - 0.5f32.sqrt()).abs() < 1e-6);
        assert_eq!(likeness(&[1.0, 0.0], &[1.0]), None, "of different models");
        assert_eq!(likeness(&[0.0, 0.0], &[1.0, 0.0]), None, "silence sounds like nobody");
        assert_eq!(likeness(&[], &[]), None);
    }

    #[test]
    fn a_speaker_is_offered_the_name_of_the_voice_they_sound_most_like() {
        let jane = known("Jane", &[1.0, 0.0, 0.0]);
        let priya = known("Priya", &[0.0, 1.0, 0.0]);
        let prints = [print(1, None, &[0.2, 0.9, 0.1]), print(2, None, &[0.9, 0.3, 0.0]), print(3, None, &[0.0, 0.1, 1.0])];
        assert_eq!(suggested(&prints, &[jane.clone(), priya.clone()]), [(1, "Priya".into()), (2, "Jane".into())]);
        // Just alike enough, and just not.
        let jane = std::slice::from_ref(&jane);
        assert_eq!(suggested(&[print(1, None, &[0.5, 0.866, 0.0])], jane), [(1, "Jane".into())]);
        assert_eq!(suggested(&[print(1, None, &[0.495, 0.869, 0.0])], jane), []);
        assert_eq!(suggested(&prints, &[]), []);
    }

    #[test]
    fn a_speaker_who_has_a_name_is_offered_none() {
        let jane = known("Jane", &[1.0, 0.0]);
        assert_eq!(suggested(&[print(1, Some("Joan"), &[1.0, 0.0])], &[jane]), []);
    }

    #[test]
    fn a_name_is_offered_once_to_whoever_sounds_most_like_it() {
        let jane = [known("Jane", &[1.0, 0.0]), known("Jane", &[0.8, 0.6])];
        let prints = [print(1, None, &[0.9, 0.44]), print(2, None, &[0.8, 0.6]), print(3, None, &[0.8, 0.6])];
        assert_eq!(suggested(&prints, &jane), [(2, "Jane".into())], "the same likeness: the first speaker");
        // Somebody in the meeting has that name already.
        let taken = HashSet::from(["Jane".to_owned()]);
        assert!(suggest(&prints, &jane, &taken).is_empty());
        // Then whoever comes next is offered.
        let both = [jane[0].clone(), known("Joan", &[0.7, 0.714])];
        assert_eq!(suggest(&prints[..1], &both, &taken).into_iter().collect::<Vec<_>>(), [(1, "Joan".into())]);
    }

    #[test]
    fn a_name_that_somebody_in_the_meeting_has_is_offered_to_nobody_else_there() {
        use tmee_model::live::{Segment, SegmentId, Speaker};
        use tmee_model::{AudioPreset, TrackKind};
        use tmee_store::NewMeeting;

        let d = tempfile::tempdir().unwrap();
        let lib = Library::open(&d.path().join("tmee.sqlite"), &d.path().join("Library")).unwrap();
        // A meeting with a line of each speaker, who sound like `voices`.
        let told_apart = |started_at: i64, voices: &[[f32; 2]]| {
            let id = lib.create_meeting(NewMeeting { folder: lib.inbox(), title: "Sync".into(), started_at, audio_preset: AudioPreset::SystemAndMic, video: None }).unwrap().id;
            let (mut lines, mut prints) = (Vec::new(), Vec::new());
            for (i, voice) in voices.iter().enumerate() {
                let cluster = i as i64 + 1;
                let speaker = Some(Speaker { cluster, name: format!("Speaker {cluster}") });
                lines.push(Segment { speaker, id: SegmentId::new(), meeting: id.clone(), track: TrackKind::System, start_ms: cluster * 1000, end_ms: cluster * 1000 + 900, text: "hi".into(), translation: None });
                prints.push(print(cluster, None, voice));
            }
            lib.save_speakers(&id, &[], &lines, &prints).unwrap();
            id
        };
        let earlier = told_apart(1000, &[[1.0, 0.0]]);
        assert!(suggested_names(&lib, &earlier).unwrap().is_empty(), "nobody has a name yet");
        lib.rename_speaker(&earlier, 1, "Priya").unwrap();
        assert!(suggested_names(&lib, &earlier).unwrap().is_empty(), "a speaker is not told that they sound like themselves");

        // Both speakers of a later meeting sound like Priya, the second more so.
        let id = told_apart(2000, &[[0.8, 0.6], [0.9, 0.1]]);
        assert_eq!(suggested_names(&lib, &id).unwrap(), BTreeMap::from([(2, "Priya".to_owned())]));
        // The user says that the first is Priya: then the second is not.
        lib.rename_speaker(&id, 1, "Priya").unwrap();
        assert!(suggested_names(&lib, &id).unwrap().is_empty());
    }

    #[test]
    fn voices_of_another_model_are_not_compared() {
        let mut other = known("Jane", &[1.0, 0.0]);
        other.model = "n".into();
        assert_eq!(suggested(&[print(1, None, &[1.0, 0.0])], &[other]), []);
    }
}
