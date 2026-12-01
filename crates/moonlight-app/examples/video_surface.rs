//! Renders a synthetic NV12 frame through gpui's video `surface()` — a smoke
//! test for the patched renderers (Windows D3D11 / Linux wgpu). On macOS the
//! surface path uses CVPixelBuffers instead, so this example is a no-op there.
//!
//! `cargo run -p moonlight-app --example video_surface [seconds]`

#[cfg(target_os = "macos")]
fn main() {
    eprintln!("video_surface exercises the Windows/Linux surface path; nothing to do on macOS");
}

#[cfg(not(target_os = "macos"))]
fn main() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    #[cfg_attr(not(target_os = "macos"), allow(unused_imports))]
    use gpui::{
        AppContext, Application, Bounds, Context, IntoElement, ObjectFit, ParentElement, Render,
        Styled, StyledImage, VideoFrame, VideoFrameData, Window, WindowBounds, WindowOptions, div,
        px, rgb, size, surface,
    };

    /// Colour bars (BT.601 full range), shifted by `t` so it animates.
    fn bars(w: u32, h: u32, t: u32) -> VideoFrame {
        // (Y, Cb, Cr) for white, yellow, cyan, green, magenta, red, blue, black
        const BARS: [(u8, u8, u8); 8] = [
            (255, 128, 128),
            (226, 0, 149),
            (179, 171, 0),
            (150, 44, 21),
            (105, 212, 235),
            (76, 85, 255),
            (29, 255, 107),
            (0, 128, 128),
        ];
        let bar = |x: u32| BARS[(((x + t) * 8 / w) % 8) as usize];
        let mut y = vec![0u8; (w * h) as usize];
        let mut uv = vec![0u8; (w * h / 2) as usize];
        for row in 0..h {
            for x in 0..w {
                y[(row * w + x) as usize] = bar(x).0;
            }
        }
        for row in 0..h / 2 {
            for cx in 0..w / 2 {
                let (_, cb, cr) = bar(cx * 2);
                let i = (row * w + cx * 2) as usize;
                uv[i] = cb;
                uv[i + 1] = cr;
            }
        }
        VideoFrame::new(
            w,
            h,
            VideoFrameData::Nv12 {
                y,
                y_stride: w,
                uv,
                uv_stride: w,
            },
        )
    }

    struct View {
        started: Instant,
        frames: u32,
    }

    impl Render for View {
        fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            window.request_animation_frame();
            self.frames += 1;
            let frame = Arc::new(bars(640, 360, self.frames * 4));
            if self.started.elapsed() > Duration::from_secs(1) && self.frames % 60 == 0 {
                eprintln!("rendered {} frames", self.frames);
            }
            div()
                .size_full()
                .bg(rgb(0x202020))
                .p_4()
                .child(surface(frame).size_full().object_fit(ObjectFit::Contain))
        }
    }

    let secs: u64 = std::env::args()
        .nth(1)
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    Application::with_platform(gpui_platform::current_platform(false)).run(move |cx| {
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                    None,
                    size(px(800.), px(480.)),
                    cx,
                ))),
                ..Default::default()
            },
            |_, cx| {
                cx.new(|_| View {
                    started: Instant::now(),
                    frames: 0,
                })
            },
        )
        .unwrap();
        if secs > 0 {
            cx.spawn(async move |cx| {
                cx.background_executor()
                    .timer(Duration::from_secs(secs))
                    .await;
                let _ = cx.update(|cx| cx.quit());
            })
            .detach();
        }
    });
}
