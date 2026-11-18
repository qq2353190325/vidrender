//! Golden-frame regression for the big kernel (M3).
//!
//! Renders fixed compositions, extracts a few exact frames, and compares them
//! pixel-by-pixel against committed PNG baselines. No upstream runtime, Node,
//! or browser download is needed — only ffmpeg, which the small kernel already
//! requires.
//!
//! First run on a new machine: `VIDRENDER_UPDATE_GOLDEN=1 cargo test -p vidrender
//! --test golden_frames` writes the baselines under `tests/golden/`.
//! Baselines are Windows/WebView2 captures; macOS needs its own set.

#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;

use vidrender::{render_webview, EncoderMode, RenderRequest};

struct Case {
    name: &'static str,
    example: &'static str,
    frames: &'static [u32],
}

const CASES: &[Case] = &[
    Case {
        name: "hello",
        example: "hello",
        frames: &[0, 45, 89],
    },
    Case {
        name: "clip",
        example: "clip",
        frames: &[15, 45, 75],
    },
];

fn workspace_root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
}

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("golden")
}

fn ffmpeg(args: &[&str]) -> Vec<u8> {
    let output = Command::new("ffmpeg")
        .args(args)
        .output()
        .expect("ffmpeg must be installed (the small kernel already requires it)");
    assert!(
        output.status.success(),
        "ffmpeg failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output.stdout
}

fn render_case(case: &Case, output: &Path) {
    let html = workspace_root()
        .join("examples")
        .join(case.example)
        .join("index.html");
    render_webview(RenderRequest {
        html_path: html,
        output: output.to_path_buf(),
        width: None,
        height: None,
        fps: None,
        duration: None,
        crf: 18,
        encoder: EncoderMode::Pipe,
        frame_range: None,
        audio: None,
        loop_audio: true,
        on_progress: None,
    })
    .expect("composition should render");
}

fn frame_filter(index: u32) -> String {
    format!("select=eq(n\\,{index})")
}

fn decode_frame(mp4: &Path, index: u32) -> Vec<u8> {
    let filter = frame_filter(index);
    ffmpeg(&[
        "-v",
        "error",
        "-i",
        &mp4.to_string_lossy(),
        "-vf",
        &filter,
        "-frames:v",
        "1",
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-",
    ])
}

fn decode_png(path: &Path) -> Vec<u8> {
    ffmpeg(&[
        "-v",
        "error",
        "-i",
        &path.to_string_lossy(),
        "-f",
        "rawvideo",
        "-pix_fmt",
        "rgb24",
        "-",
    ])
}

fn write_baseline(mp4: &Path, index: u32, path: &Path) {
    let filter = frame_filter(index);
    let path_text = path.to_string_lossy();
    ffmpeg(&[
        "-v",
        "error",
        "-i",
        &mp4.to_string_lossy(),
        "-vf",
        &filter,
        "-frames:v",
        "1",
        "-y",
        &path_text,
    ]);
}

fn compare(actual: &[u8], expected: &[u8], label: &str) {
    assert_eq!(
        actual.len(),
        expected.len(),
        "{label}: frame size changed ({} vs {} bytes)",
        actual.len(),
        expected.len()
    );
    let mut total = 0u64;
    let mut outliers = 0u64;
    for (a, b) in actual.iter().zip(expected.iter()) {
        let diff = (*a as i32 - *b as i32).unsigned_abs() as u64;
        total += diff;
        if diff > 16 {
            outliers += 1;
        }
    }
    let mean = total as f64 / actual.len() as f64;
    let bad = outliers as f64 / actual.len() as f64;
    assert!(
        mean <= 3.0 && bad <= 0.01,
        "{label}: mean abs diff {mean:.2} (>3) or outlier fraction {bad:.4} (>0.01)"
    );
}

#[test]
fn rendered_frames_match_golden_baselines() {
    let update = std::env::var_os("VIDRENDER_UPDATE_GOLDEN").is_some();
    let dir = golden_dir();
    if update {
        std::fs::create_dir_all(&dir).unwrap();
    }

    for case in CASES {
        let tmp = std::env::temp_dir().join(format!(
            "vidrender-golden-{}-{}",
            std::process::id(),
            case.name
        ));
        std::fs::create_dir_all(&tmp).unwrap();
        let mp4 = tmp.join("out.mp4");
        render_case(case, &mp4);

        for &index in case.frames {
            let baseline = dir.join(format!("{}_{:03}.png", case.name, index));
            let actual = decode_frame(&mp4, index);
            if update {
                write_baseline(&mp4, index, &baseline);
                eprintln!("wrote {}", baseline.display());
                continue;
            }
            assert!(
                baseline.exists(),
                "missing baseline {} — run with VIDRENDER_UPDATE_GOLDEN=1 first",
                baseline.display()
            );
            compare(&actual, &decode_png(&baseline), &format!("{} frame {index}", case.name));
        }

        let _ = std::fs::remove_dir_all(&tmp);
    }
}
