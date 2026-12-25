//! The PROTOCOL.md §5.1 rules a receiver relies on, checked on one encoded
//! frame, so `od-sender probe` can validate a GPU's encoder without a
//! receiver. Ported from the Annex B checks of martinhoess/opendisplay-win
//! `tools/mock_receiver.py`. No Windows API, so it unit-tests anywhere.

use opendisplay_proto::video::{NalType, START_CODE, nal_units, normalize_start_codes};

/// What the encoder writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Codec {
    #[default]
    H264,
    Hevc,
}

impl std::fmt::Display for Codec {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
        })
    }
}

/// The encoder is at fault, not the capture: the context of an error after
/// which another codec may still work.
#[derive(Debug, Clone, Copy)]
pub struct EncoderTrouble(pub Codec);

impl std::fmt::Display for EncoderTrouble {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the {} encoder", self.0)
    }
}

/// What a NAL unit is, in either codec.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Nal {
    /// A parameter set, by its place in the codec's order.
    Set(usize),
    Idr,
    /// Any other picture data.
    Slice,
    Delimiter,
    Other,
}

impl Codec {
    /// The parameter sets, each referring to the one before it.
    fn sets(self) -> usize {
        match self {
            Self::H264 => 2, // SPS, PPS
            Self::Hevc => 3, // VPS, SPS, PPS
        }
    }

    fn nal(self, nal: &[u8]) -> Nal {
        let Some(&first) = nal.first() else {
            return Nal::Other;
        };
        match self {
            Self::H264 => match NalType::of(nal) {
                Some(NalType::Sps) => Nal::Set(0),
                Some(NalType::Pps) => Nal::Set(1),
                Some(NalType::IdrSlice) => Nal::Idr,
                Some(NalType::AccessUnitDelimiter) => Nal::Delimiter,
                Some(t) if t.is_vcl() => Nal::Slice,
                _ => Nal::Other,
            },
            // H.265 table 7-1.
            Self::Hevc => match (first >> 1) & 0x3f {
                19 | 20 => Nal::Idr,
                0..=31 => Nal::Slice,
                t @ 32..=34 => Nal::Set(usize::from(t) - 32),
                35 => Nal::Delimiter,
                _ => Nal::Other,
            },
        }
    }
}

/// One access unit from the encoder, ready for the wire (§5.1).
pub struct Encoded {
    pub annexb: Vec<u8>,
    pub idr: bool,
    /// When its picture was captured, as the encoder was told.
    pub stamp: f64,
}

/// What breaks §5.1 in the access unit `au`; empty when it conforms.
pub fn problems(codec: Codec, au: &[u8]) -> Vec<&'static str> {
    let mut out = Vec::new();
    if !au.starts_with(&START_CODE) {
        out.push("does not start with a 4-byte start code");
    }
    let three_byte = (0..au.len().saturating_sub(2))
        .any(|i| au[i..i + 3] == [0, 0, 1] && (i == 0 || au[i - 1] != 0));
    if three_byte {
        out.push("has a 3-byte start code");
    }
    let nals: Vec<Nal> = nal_units(au).map(|n| codec.nal(n)).collect();
    if !nals.iter().any(|n| matches!(n, Nal::Idr | Nal::Slice)) {
        out.push("carries no picture data");
    }
    match nals.iter().position(|&n| n == Nal::Idr) {
        Some(idr) => {
            if !(0..codec.sets()).all(|i| nals[..idr].contains(&Nal::Set(i))) {
                out.push("is a keyframe without its parameter sets in front");
            }
        }
        None => {
            if nals.iter().any(|n| matches!(n, Nal::Set(_))) {
                out.push(
                    "carries parameter sets on a non-keyframe (the Android receiver rebuilds its decoder)",
                );
            }
        }
    }
    out
}

/// Turns what the encoder emits into §5.1 access units on the live path.
/// Keyframes get the parameter sets (SPS and PPS; HEVC also VPS) in front,
/// taken from the frame or from the last complete, matching ones;
/// non-keyframes lose parameter sets that repeat those (Intel Quick Sync
/// puts the PPS on every frame, and the Android receiver rebuilds its
/// decoder on any parameter set). A frame it cannot make conform is dropped,
/// and a keyframe is then needed.
#[derive(Default)]
pub struct Assembler {
    codec: Codec,
    /// The sets of the last good keyframe, all or none.
    known: Option<Vec<Vec<u8>>>,
}

impl Assembler {
    pub fn new(codec: Codec) -> Self {
        Self { codec, known: None }
    }

    /// One encoder output as a wire access unit, or why it was dropped.
    /// `sequence_header`: the encoder's own parameter sets, asked only when
    /// a keyframe comes without them and none are known.
    pub fn push(
        &mut self,
        raw: &[u8],
        sequence_header: impl FnOnce() -> Vec<u8>,
    ) -> Result<Encoded, &'static str> {
        let codec = self.codec;
        let annexb = normalize_start_codes(raw);
        let nals: Vec<(Nal, &[u8])> = nal_units(&annexb).map(|n| (codec.nal(n), n)).collect();
        // Every parameter set counts, not just the first: one of each is
        // kept, so a second, different one would be lost.
        let mut own: Vec<Option<&[u8]>> = Vec::new();
        for i in 0..codec.sets() {
            let mut of = nals.iter().filter(|(k, _)| *k == Nal::Set(i));
            let first = of.next().map(|(_, n)| *n);
            if of.any(|(_, n)| Some(*n) != first) {
                return Err("an access unit carries two different parameter sets of a kind");
            }
            own.push(first);
        }
        // Whether set `i` came along and is not the known one.
        let is_new = |known: &Option<Vec<Vec<u8>>>, i: usize| {
            own[i].is_some_and(|n| known.as_ref().is_none_or(|k| k[i] != n))
        };
        let plain = |(k, _): &&(Nal, &[u8])| !matches!(k, Nal::Set(_));
        if !nals.iter().any(|(k, _)| *k == Nal::Idr) {
            if (0..own.len()).any(|i| is_new(&self.known, i)) {
                return Err("a non-keyframe changes the parameter sets");
            }
            let out = join(nals.iter().filter(plain).map(|(_, n)| *n));
            return checked(codec, out, false);
        }
        // A new set without one that refers to it: what is known no longer
        // fits.
        if (0..own.len())
            .any(|i| is_new(&self.known, i) && own[i + 1..].iter().any(Option::is_none))
        {
            self.known = None;
            return Err("a keyframe has a new parameter set without the ones that refer to it");
        }
        let sets: Vec<Vec<u8>> = if own.iter().all(Option::is_some) {
            own.iter().flatten().map(|n| n.to_vec()).collect()
        } else if let Some(known) = &self.known {
            // The last sets alone may change; those they refer to are known.
            let either = |(n, k): (&Option<&[u8]>, &Vec<u8>)| n.map_or(k.clone(), <[u8]>::to_vec);
            own.iter().zip(known).map(either).collect()
        } else {
            let header = sequence_header();
            let units: Vec<&[u8]> = nal_units(&header).collect();
            let mut sets = Vec::new();
            for (i, own) in own.iter().enumerate() {
                match units.iter().find(|n| codec.nal(n) == Nal::Set(i)) {
                    Some(n) if own.is_none_or(|o| o == *n) => sets.push(n.to_vec()),
                    _ => return Err("a keyframe without its parameter sets"),
                }
            }
            sets
        };
        // The delimiter first (H.264 7.4.1.2.3, H.265 7.4.2.4.4), then the
        // parameter sets and the rest.
        let delimiter = nals.iter().filter(|(k, _)| *k == Nal::Delimiter);
        let rest = nals
            .iter()
            .filter(plain)
            .filter(|(k, _)| *k != Nal::Delimiter);
        let out = join(
            delimiter
                .map(|(_, n)| *n)
                .chain(sets.iter().map(Vec::as_slice))
                .chain(rest.map(|(_, n)| *n)),
        );
        let au = checked(codec, out, true)?;
        self.known = Some(sets);
        Ok(au)
    }
}

fn join<'a>(nals: impl Iterator<Item = &'a [u8]>) -> Vec<u8> {
    let mut out = Vec::new();
    for n in nals {
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(n);
    }
    out
}

fn checked(codec: Codec, annexb: Vec<u8>, idr: bool) -> Result<Encoded, &'static str> {
    match problems(codec, &annexb).first() {
        Some(p) => Err(p),
        None => Ok(Encoded {
            annexb,
            idr,
            stamp: 0.0,
        }),
    }
}

/// NAL units as Intel Quick Sync emits them, from arifburhan's report and
/// fix (arifburhan/opendisplay-win b257eb3), shared with `encoder`'s tests.
#[cfg(test)]
pub(crate) mod fixtures {
    pub const SPS: &[u8] = &[0x27, 0x64, 0x00, 0x28, 0xac];
    pub const PPS: &[u8] = &[0x28, 0xee, 0x3c, 0xb0];
    pub const AUD: &[u8] = &[0x09, 0xf0];
    pub const SEI: &[u8] = &[0x06, 0x05, 0x01];
    pub const SLICE: &[u8] = &[0x21, 0x9a, 0x00, 0x00, 0x03, 0x01, 0x42];
    pub const IDR: &[u8] = &[0x25, 0x88, 0x84, 0x00, 0x03, 0x21];

    /// An access unit of `nals` with 4-byte start codes.
    pub fn au(nals: &[&[u8]]) -> Vec<u8> {
        nals.iter()
            .flat_map(|n| [&[0u8, 0, 0, 1][..], n].concat())
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::{Assembler, Codec};

    fn problems(au: &[u8]) -> Vec<&'static str> {
        super::problems(Codec::H264, au)
    }

    const PPS2: &[u8] = &[0x28, 0xee, 0x3c, 0x80];
    const SPS2: &[u8] = &[0x27, 0x64, 0x00, 0x1f, 0xac];

    fn none() -> Vec<u8> {
        Vec::new()
    }

    #[test]
    fn the_live_path_strips_repeated_and_drops_changed_parameter_sets() {
        let mut a = Assembler::default();
        assert_eq!(
            a.push(&au(&[SPS, PPS, IDR]), none).unwrap().annexb,
            au(&[SPS, PPS, IDR])
        );
        // Quick Sync's PPS on every frame goes.
        let p = a.push(&au(&[AUD, PPS, SEI, SLICE]), none).unwrap();
        assert_eq!(p.annexb, au(&[AUD, SEI, SLICE]));
        // A changed one would rebuild the receiver's decoder: dropped.
        assert!(a.push(&au(&[AUD, PPS2, SLICE]), none).is_err());
        assert!(a.push(&au(&[SPS2, SLICE]), none).is_err());
        // Also behind a repeated one, and on a keyframe.
        assert!(a.push(&au(&[AUD, PPS, PPS2, SLICE]), none).is_err());
        assert!(a.push(&au(&[SPS, PPS, PPS2, IDR]), none).is_err());
        assert!(a.push(&au(&[SPS, PPS, PPS, IDR]), none).is_ok());
        // Picture-less output is dropped too.
        assert!(a.push(&au(&[SEI]), none).is_err());
    }

    #[test]
    fn a_keyframe_needs_a_complete_matching_pair() {
        let mut a = Assembler::default();
        // Nothing known and nothing from the encoder: no bare keyframe.
        assert!(a.push(&au(&[IDR]), none).is_err());
        // The encoder's sequence header completes it.
        let got = a.push(&au(&[AUD, IDR]), || au(&[SPS, PPS])).unwrap();
        assert_eq!(got.annexb, au(&[AUD, SPS, PPS, IDR]));
        assert!(got.idr);
        // Known now: a bare keyframe gets the pair.
        assert_eq!(
            a.push(&au(&[IDR]), none).unwrap().annexb,
            au(&[SPS, PPS, IDR])
        );
        // The same SPS alone gets the known PPS.
        assert_eq!(
            a.push(&au(&[SPS, IDR]), none).unwrap().annexb,
            au(&[SPS, PPS, IDR])
        );
        // A new PPS alone is fine with the known SPS, and becomes known.
        assert_eq!(
            a.push(&au(&[PPS2, IDR]), none).unwrap().annexb,
            au(&[SPS, PPS2, IDR])
        );
        assert!(a.push(&au(&[PPS2, SLICE]), none).is_ok());
        // A new SPS without its PPS: dropped, and the old pair is no longer
        // trusted for the bare keyframe that follows.
        assert!(a.push(&au(&[SPS2, IDR]), none).is_err());
        assert!(a.push(&au(&[IDR]), none).is_err());
        // Parameter sets behind the slice are moved in front.
        assert_eq!(
            a.push(&au(&[IDR, SPS, PPS]), none).unwrap().annexb,
            au(&[SPS, PPS, IDR])
        );
    }

    // HEVC: two-byte NAL headers, the type in bits 1-6 of the first.
    const H_VPS: &[u8] = &[0x40, 0x01, 0x0c];
    const H_SPS: &[u8] = &[0x42, 0x01, 0x01];
    const H_SPS2: &[u8] = &[0x42, 0x01, 0x02];
    const H_PPS: &[u8] = &[0x44, 0x01, 0xc1];
    const H_PPS2: &[u8] = &[0x44, 0x01, 0xc2];
    const H_AUD: &[u8] = &[0x46, 0x01, 0x50];
    const H_SEI: &[u8] = &[0x4e, 0x01, 0x05];
    const H_IDR_W_RADL: &[u8] = &[0x26, 0x01, 0xaf];
    const H_IDR_N_LP: &[u8] = &[0x28, 0x01, 0xaf];
    const H_TRAIL: &[u8] = &[0x02, 0x01, 0xd0];

    #[test]
    fn hevc_keyframes_carry_all_three_sets_and_other_frames_none() {
        let mut a = Assembler::new(Codec::Hevc);
        assert!(a.push(&au(&[H_IDR_W_RADL]), none).is_err());
        let key = a
            .push(
                &au(&[H_AUD, H_VPS, H_SPS, H_PPS, H_SEI, H_IDR_W_RADL]),
                none,
            )
            .unwrap();
        assert!(key.idr);
        assert_eq!(
            key.annexb,
            au(&[H_AUD, H_VPS, H_SPS, H_PPS, H_SEI, H_IDR_W_RADL])
        );
        let p = a.push(&au(&[H_AUD, H_PPS, H_TRAIL]), none).unwrap();
        assert!(!p.idr);
        assert_eq!(p.annexb, au(&[H_AUD, H_TRAIL]));
        assert!(a.push(&au(&[H_PPS2, H_TRAIL]), none).is_err());
        // Later keyframes may come bare, or with a new PPS alone.
        assert_eq!(
            a.push(&au(&[H_IDR_N_LP]), none).unwrap().annexb,
            au(&[H_VPS, H_SPS, H_PPS, H_IDR_N_LP])
        );
        assert_eq!(
            a.push(&au(&[H_PPS2, H_IDR_N_LP]), none).unwrap().annexb,
            au(&[H_VPS, H_SPS, H_PPS2, H_IDR_N_LP])
        );
        // A new SPS needs its PPS.
        assert!(a.push(&au(&[H_SPS2, H_IDR_N_LP]), none).is_err());
        assert!(a.push(&au(&[H_IDR_N_LP]), none).is_err());
    }

    #[test]
    fn hevc_takes_the_encoders_own_header_when_a_keyframe_has_none() {
        let mut a = Assembler::new(Codec::Hevc);
        let header = || au(&[H_VPS, H_SPS, H_PPS]);
        assert_eq!(
            a.push(&au(&[H_IDR_N_LP]), header).unwrap().annexb,
            au(&[H_VPS, H_SPS, H_PPS, H_IDR_N_LP])
        );
        let mut a = Assembler::new(Codec::Hevc);
        let short = || au(&[H_SPS, H_PPS]);
        assert!(a.push(&au(&[H_IDR_N_LP]), short).is_err(), "no VPS");
    }

    #[test]
    fn a_keyframe_with_its_parameter_sets_and_a_plain_p_frame_conform() {
        assert!(problems(&au(&[SPS, PPS, IDR])).is_empty());
        assert!(problems(&au(&[AUD, SPS, PPS, SEI, IDR])).is_empty());
        assert!(problems(&au(&[AUD, SEI, SLICE])).is_empty());
    }

    #[test]
    fn the_quick_sync_pps_on_p_frames_is_caught() {
        let got = problems(&au(&[AUD, PPS, SEI, SLICE]));
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].contains("non-keyframe"));
    }

    #[test]
    fn a_keyframe_without_parameter_sets_is_caught() {
        assert_eq!(
            problems(&au(&[IDR])),
            ["is a keyframe without its parameter sets in front"]
        );
        // Behind the slice is too late for a decoder.
        assert_eq!(problems(&au(&[IDR, SPS, PPS])).len(), 1);
    }

    #[test]
    fn framing_mistakes_are_caught() {
        // A 3-byte start code in front of the slice.
        let mut three = au(&[SPS, PPS]);
        three.extend_from_slice(&[0, 0, 1]);
        three.extend_from_slice(IDR);
        assert!(problems(&three).contains(&"has a 3-byte start code"));
        // A control message is never a video frame (§4).
        let json = br#"{"type":"ping"}"#;
        assert!(problems(json).contains(&"does not start with a 4-byte start code"));
        assert!(problems(&au(&[SPS, PPS])).contains(&"carries no picture data"));
    }
}
