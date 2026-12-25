//! The codec and frame rate for a receiver, on top of the desktop planner
//! shared with the Linux sender (which has no HEVC encoder). No Windows
//! API, so it unit-tests anywhere.

use opendisplay_proto::control::Hello;

use crate::annexb::Codec;
use crate::desktop::{self, DesktopOptions, DesktopPlan, H264, HEVC, PlanError};

/// The rate every receiver and monitor takes.
const COMMON_FPS: u32 = 60;

/// The plan for `hello`. With `hevc` (this PC encodes it) a receiver that
/// decodes HEVC gets that: receivers offer more than 60 fps only there. The
/// desktop is the H.264 one either way: the driver's modes (`modes`) are
/// for that, and a changed codec must not move windows.
pub fn plan(hello: &Hello, opts: &DesktopOptions, hevc: bool) -> Result<DesktopPlan, PlanError> {
    let h264 = desktop::plan(hello, opts);
    let mut plan = match hevc.then(|| desktop::plan_codec(hello, opts, HEVC)) {
        Some(Ok(better))
            if h264.as_ref().is_ok_and(|p| {
                p.output == better.output && p.stream.width <= better.stream.width
            }) || h264.is_err() =>
        {
            better
        }
        _ => h264?,
    };
    // Between 60 and the panel's rate (H.264's limit at a large size, say)
    // frames stay on the panel for uneven times: an even 60 looks smoother.
    if plan.stream.fps > COMMON_FPS && plan.stream.fps < plan.output.hz && opts.max_fps.is_none() {
        plan.stream.fps = COMMON_FPS;
    }
    // No need to draw a desktop twice as often as it is sent.
    if plan.stream.fps <= COMMON_FPS {
        plan.output.hz = plan.output.hz.min(COMMON_FPS);
    }
    Ok(plan)
}

/// The encoder's codec for a plan.
pub fn codec(plan: &DesktopPlan) -> Codec {
    if plan.stream.codec == H264 {
        Codec::H264
    } else {
        Codec::Hevc
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::ScalePolicy;
    use opendisplay_proto::control::{Panel, VideoCap};

    const OPTS: DesktopOptions = DesktopOptions {
        scale: ScalePolicy::Mac,
        max_fps: None,
    };

    fn cap(codec: &str, side: Option<u32>, fps: u32) -> VideoCap {
        VideoCap {
            codec: codec.into(),
            max_width: side,
            max_height: side,
            max_frame_rate: Some(fps),
            max_pixels_per_second: None,
        }
    }

    fn receiver((w, h): (u32, u32), hz: u32, caps: Vec<VideoCap>) -> Hello {
        Hello {
            pv: Some(6),
            display_max_frame_rate: Some(hz),
            panel: Some(Panel {
                pixels_wide: Some(w),
                pixels_high: Some(h),
                scale: Some(2.0),
                ..Default::default()
            }),
            video_caps: Some(caps),
            ..Default::default()
        }
    }

    /// (codec, stream fps, monitor hz)
    fn got(h: &Hello, opts: &DesktopOptions, hevc: bool) -> (Codec, u32, u32) {
        let p = plan(h, opts, hevc).unwrap();
        (codec(&p), p.stream.fps, p.output.hz)
    }

    #[test]
    fn a_120_hz_ipad_gets_120_fps_in_hevc_only() {
        let ipad = receiver(
            (2732, 2048),
            120,
            vec![cap("h264", None, 60), cap("hevc", Some(2732), 120)],
        );
        assert_eq!(got(&ipad, &OPTS, true), (Codec::Hevc, 120, 120));
        assert_eq!(got(&ipad, &OPTS, false), (Codec::H264, 60, 60));
        // Tailscale, or the battery saver.
        let capped = DesktopOptions {
            max_fps: Some(60.0),
            ..OPTS
        };
        assert_eq!(got(&ipad, &capped, true), (Codec::Hevc, 60, 60));
    }

    #[test]
    fn a_receiver_without_hevc_keeps_h264() {
        let plain = receiver((2160, 1620), 60, vec![cap("h264", None, 60)]);
        assert_eq!(got(&plain, &OPTS, true), (Codec::H264, 60, 60));
        let only = receiver((2160, 1620), 60, vec![cap("hevc", None, 60)]);
        assert_eq!(got(&only, &OPTS, true), (Codec::Hevc, 60, 60));
        assert!(plan(&only, &OPTS, false).is_err());
    }

    #[test]
    fn an_uneven_rate_becomes_60() {
        // High@L5.2 allows 93 fps at this size.
        let h = receiver((2732, 2048), 120, vec![cap("h264", None, 120)]);
        assert_eq!(got(&h, &OPTS, true), (Codec::H264, 60, 60));
        let asked = DesktopOptions {
            max_fps: Some(90.0),
            ..OPTS
        };
        assert_eq!(got(&h, &asked, true), (Codec::H264, 90, 120));
    }

    #[test]
    fn hevc_never_changes_the_desktop() {
        // 5K: H.264 shrinks the desktop to 4096x2304, which is the mode the
        // driver has.
        let h = receiver(
            (5120, 2880),
            60,
            vec![cap("h264", None, 60), cap("hevc", None, 60)],
        );
        let p = plan(&h, &OPTS, true).unwrap();
        assert_eq!((p.output.width, codec(&p)), (4096, Codec::H264));
    }
}
