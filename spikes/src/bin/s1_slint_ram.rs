use std::rc::Rc;
use std::time::{Duration, Instant};
use slint::{ModelRc, SharedString, VecModel};

slint::slint! {
    import { ListView } from "std-widgets.slint";

    export struct SpikeRow {
        index: int,
        title: string,
        artist: string,
        album: string,
        source: string,
        duration: string,
    }

    export component SpikeWindow inherits Window {
        title: "Oplos S1 Spike";
        preferred-width: 1000px;
        preferred-height: 640px;
        background: #13161f;

        in property <[SpikeRow]> rows;
        in property <image> cover;

        VerticalLayout {
            padding: 16px;
            spacing: 12px;
            HorizontalLayout {
                spacing: 12px;
                Image {
                    source: root.cover;
                    width: 48px;
                    height: 48px;
                }
                Text {
                    text: "Oplos S1 — 100 Virtual Rows (Software Renderer)";
                    color: #f2efe8;
                    font-size: 16px;
                    vertical-alignment: center;
                }
            }
            ListView {
                for row in root.rows: Rectangle {
                    height: 36px;
                    background: mod(row.index, 2) == 0 ? #161a24 : #13161f;
                    HorizontalLayout {
                        padding-left: 12px;
                        padding-right: 12px;
                        spacing: 12px;
                        Text { text: row.index; width: 32px; color: #949cb0; vertical-alignment: center; }
                        Text { text: row.title; horizontal-stretch: 2; color: #f2efe8; vertical-alignment: center; }
                        Text { text: row.artist; horizontal-stretch: 1; color: #949cb0; vertical-alignment: center; }
                        Text { text: row.source; width: 48px; color: #e0a43b; vertical-alignment: center; }
                        Text { text: row.duration; width: 48px; color: #949cb0; vertical-alignment: center; horizontal-alignment: right; }
                    }
                }
            }
        }
    }
}

fn main() {
    let start = Instant::now();
    let app = SpikeWindow::new().expect("create window");

    // Create a 256x256 cover art image buffer in RAM
    let mut buf = slint::SharedPixelBuffer::<slint::Rgb8Pixel>::new(256, 256);
    for (i, px) in buf.make_mut_slice().iter_mut().enumerate() {
        px.r = (i % 256) as u8;
        px.g = 80;
        px.b = 120;
    }
    app.set_cover(slint::Image::from_rgb8(buf));

    let items: Vec<SpikeRow> = (1..=100)
        .map(|i| SpikeRow {
            index: i,
            title: SharedString::from(format!("Lagu Contoh Nomor {i}")),
            artist: SharedString::from("Artis Indonesia"),
            album: SharedString::from("Album Pertama"),
            source: SharedString::from(if i % 10 == 0 { "YT" } else { "FLAC" }),
            duration: SharedString::from("3:42"),
        })
        .collect();
    app.set_rows(ModelRc::from(Rc::new(VecModel::from(items))));

    app.show().expect("show window");
    println!("STARTUP_MS={}", start.elapsed().as_millis());

    let auto_close = std::env::args().any(|a| a == "--auto-close");
    if auto_close {
        slint::Timer::single_shot(Duration::from_millis(2500), || {
            let _ = slint::quit_event_loop();
        });
    }
    app.run().expect("run event loop");
}
