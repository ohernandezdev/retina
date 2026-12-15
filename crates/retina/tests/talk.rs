//! Presentations: routing, the step detector, the pieces of `retina::talk`, and `analyze` on
//! a talk made here (a camera shot, a title card that is up for two seconds, slides that
//! change beside a moving speaker, a burst of short shots).
//!
//! The talk on which the blind A/B was lost is not in the repository. Its regression test
//! runs when `RETINA_BLIND_TALK` names the file and is skipped otherwise.

mod common;

use common::{encode_av, fill, json, s, tmp};
use retina::fast::{Content, Scan};
use retina::gen::text;
use retina::talk::{self, Slide, TextLine};
use retina::util::Rgb;
use retina::watch::{Watch, WatchOut};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

const PAPER: [u8; 3] = [246, 246, 240];
const INK: [u8; 3] = [20, 20, 24];

// ---- routing ----

/// A scan of `secs` seconds at 30 fps that differs by `delta` grey levels from frame to frame.
fn scan(secs: u32, delta: f32, cuts: &[f64], steps: &[f64]) -> Scan {
    let n = secs * 30;
    let at = |t: &[f64]| t.iter().map(|t| (t * 30.0) as u32).collect::<Vec<u32>>();
    Scan {
        frames: n,
        fps: 30.0,
        delta: vec![delta; n as usize],
        active_frac: vec![0.0; n as usize],
        global: vec![false; n as usize],
        sharp: vec![1.0; n as usize],
        watch: WatchOut { cuts: at(cuts), steps: at(steps), ..Default::default() },
        ..Default::default()
    }
}

#[test]
fn a_talk_is_cuts_and_slide_changes_between_pictures_that_hold_still() {
    // A camera shot, a title card, then a slide every twenty seconds.
    let talk = scan(120, 0.05, &[5.0, 8.0], &[20.0, 40.0, 60.0, 80.0, 100.0]);
    assert_eq!(Content::detect(&talk), Content::Talk);
    // The same with a burst of fifty short shots in a live demo: most of the time is still
    // in pictures that stay.
    let mut cuts: Vec<f64> = vec![5.0, 8.0];
    cuts.extend((0..50).map(|k| 90.0 + 0.4 * k as f64));
    assert_eq!(Content::detect(&scan(120, 0.05, &cuts, &[20.0, 40.0, 60.0])), Content::Talk);
}

#[test]
fn screen_recordings_games_and_trailers_are_not_talks() {
    // No cut: a screen recording, however many screens it steps through.
    assert_eq!(Content::detect(&scan(120, 0.05, &[], &[10.0, 20.0, 30.0, 40.0, 50.0])), Content::Ui);
    // One cut and nothing else: not enough to call it a presentation.
    assert_eq!(Content::detect(&scan(120, 0.05, &[60.0], &[])), Content::Ui);
    // Edited screen recording: cuts, but most changes are local, every six seconds.
    let updates: Vec<f64> = (1..20).map(|k| 6.0 * k as f64).collect();
    assert_eq!(Content::detect(&scan(120, 0.05, &[30.0, 90.0], &updates)), Content::Ui);
    // Motion all the time: a game capture, whatever its cuts.
    assert_eq!(Content::detect(&scan(120, 1.6, &[5.0, 8.0, 30.0, 60.0, 90.0], &[])), Content::Gameplay);
    // A trailer: a cut every two seconds, footage that moves under half the time.
    let cuts: Vec<f64> = (1..60).map(|k| 2.0 * k as f64).collect();
    let mut trailer = scan(120, 0.3, &cuts, &[]);
    trailer.delta.iter_mut().step_by(2).for_each(|d| *d = 0.8);
    assert_ne!(Content::detect(&trailer), Content::Talk);
    // Still pictures, but none stays four seconds: a slideshow of shots, not a talk.
    let cuts: Vec<f64> = (1..60).map(|k| 2.0 * k as f64).collect();
    assert_ne!(Content::detect(&scan(120, 0.05, &cuts, &[])), Content::Talk);
    assert_eq!(Content::parse("talk"), Some(Some(Content::Talk)));
    assert_eq!(Content::parse("presentation"), Some(Some(Content::Talk)));
    assert!(Content::Talk.screen() && Content::Ui.screen() && !Content::Gameplay.screen() && !Content::General.screen());
}

// ---- the step detector ----

/// Push `frames` greyscale frames of 320x184 at 30 fps and return what the watcher found.
fn watch(frames: u32, draw: impl Fn(u32, &mut [u8])) -> WatchOut {
    let (w, h) = (320usize, 184usize);
    let mut wt = Watch::new(w, h, 30.0, w as u32, h as u32);
    let mut y = vec![0u8; w * h];
    for f in 0..frames {
        y.fill(40);
        draw(f, &mut y);
        wt.push(&y, &[], &[], f as f64 / 30.0);
    }
    wt.finish(frames as f64 / 30.0)
}

fn block(y: &mut [u8], x0: usize, y0: usize, w: usize, h: usize, v: u8) {
    for r in y0..y0 + h {
        y[r * 320 + x0..r * 320 + x0 + w].fill(v);
    }
}

#[test]
fn a_slide_that_changes_beside_a_moving_speaker_is_a_step_not_a_cut() {
    let out = watch(240, |f, y| {
        // The slide: a panel on the left whose content is replaced at 2 s and at 5 s.
        let (x, wide) = match f {
            0..=59 => (20, 60),
            60..=149 => (60, 120),
            _ => (30, 90),
        };
        block(y, x, 40, wide, 30, 220);
        // The speaker: a small bright patch that never stops moving.
        block(y, 250 + (f as usize * 3) % 40, 120, 16, 30, 200);
    });
    assert!(out.cuts.is_empty(), "a third of the picture changing is not a cut: {:?}", out.cuts);
    assert_eq!(out.steps, vec![60, 150]);
}

#[test]
fn motion_flashes_and_small_changes_are_not_steps() {
    // Something that moves keeps moving: no step however large it is.
    let moving = watch(150, |f, y| block(y, 20 + (f as usize * 2) % 200, 40, 60, 60, 220));
    assert!(moving.steps.is_empty(), "{:?}", moving.steps);
    // A flash goes back to what was there.
    let flash = watch(150, |f, y| {
        if (60..63).contains(&f) {
            block(y, 40, 40, 120, 60, 230)
        }
    });
    assert!(flash.steps.is_empty(), "{:?}", flash.steps);
    // A caret or a pointer: too small to be a new picture.
    let caret = watch(150, |f, y| {
        if f >= 60 {
            block(y, 100, 100, 8, 12, 230)
        }
    });
    assert!(caret.steps.is_empty(), "{:?}", caret.steps);
    // The same patch appearing for good is one step, on the frame it appeared.
    let dialog = watch(150, |f, y| {
        if f >= 60 {
            block(y, 40, 40, 120, 60, 230)
        }
    });
    assert_eq!(dialog.steps, vec![60]);
}

// ---- pictures, slides, selection, coverage ----

#[test]
fn pictures_run_from_one_cut_or_step_to_the_next() {
    assert_eq!(talk::pictures(&[100, 300], &[200, 204], 400, 6), vec![(0, 99), (100, 199), (200, 299), (300, 399)]);
    assert_eq!(talk::pictures(&[], &[], 50, 6), vec![(0, 49)]);
    assert!(talk::pictures(&[10], &[], 0, 6).is_empty());
    // Bounds outside the video are ignored.
    assert_eq!(talk::pictures(&[0, 50, 400], &[], 100, 6), vec![(0, 49), (50, 99)]);
}

#[test]
fn a_picture_is_shown_once_it_has_settled_and_a_long_one_more_than_once() {
    let mut sc = scan(100, 0.0, &[], &[]);
    // States: the title settles 0.8 s after its cut; the demo settles again and again.
    sc.watch.states = vec![0, 174, 600, 900, 1500, 2100, 2700];
    let pics = talk::pictures(&[150, 210, 2800], &[], sc.frames, 6);
    let slides = talk::slides(&sc, &pics, 30.0, &|f| f as f64 / 30.0, 100.0);
    let frames: Vec<u32> = slides.iter().map(|s| s.frame).collect();
    // The two-second title card is shown at its settled frame, not 35 % into a later shot.
    assert!(frames.contains(&174), "{frames:?}");
    let title = slides.iter().find(|s| s.frame == 174).unwrap();
    assert_eq!((title.from, title.opening), (150, true));
    assert!((title.span - 2.0).abs() < 1e-6, "{}", title.span);
    // The long picture (7 s to 93 s) is shown at several of its settled states, the last
    // one among them, and every tile knows when its picture began.
    let long: Vec<&Slide> = slides.iter().filter(|s| s.from == 210).collect();
    assert!(long.len() >= 3 && long.last().unwrap().frame == 2700, "{long:?}");
    // Every picture has a tile, in time order.
    assert!(pics.iter().all(|p| slides.iter().any(|s| s.frame >= p.0 && s.frame <= p.1)));
    assert!(frames.windows(2).all(|w| w[0] < w[1]), "{frames:?}");
}

fn slide(frame: u32, span: f64) -> Slide {
    Slide { frame, from: frame, span, keep: false, opening: false }
}

#[test]
fn a_burst_of_short_shots_thins_out_and_long_slides_and_the_title_stay() {
    let mut all = vec![slide(0, 15.0), Slide { keep: true, ..slide(450, 1.7) }, slide(500, 40.0), slide(1700, 90.0)];
    all.extend((0..50).map(|k| slide(4400 + 12 * k, 0.4)));
    all.push(slide(5000, 30.0));
    let kept = talk::select(&all, 12);
    assert_eq!(kept.len(), 12);
    let frames: Vec<u32> = kept.iter().map(|s| s.frame).collect();
    for f in [0, 450, 500, 1700, 5000] {
        assert!(frames.contains(&f), "{f} was dropped: {frames:?}");
    }
    // The burst keeps a few tiles spread over it, not none and not all.
    let burst: Vec<u32> = frames.iter().copied().filter(|f| (4400..5000).contains(f)).collect();
    assert_eq!(burst.len(), 7);
    assert!(burst.windows(2).all(|w| w[1] - w[0] >= 24), "{burst:?}");
    // Nothing is lost when there is room.
    assert_eq!(talk::select(&all, 100).len(), all.len());
}

#[test]
fn overview_prefers_a_short_slide_to_an_extra_view_of_a_long_one() {
    let demo = Slide { from: 0, ..slide(300, 12.0) };
    let slides = [slide(0, 10.0), demo, slide(700, 4.0)];
    let kept = talk::overview(&slides, 2);
    assert_eq!(kept.iter().map(|s| s.frame).collect::<Vec<_>>(), vec![300, 700]);
}

#[test]
fn frames_of_one_picture_that_look_the_same_are_one_tile() {
    let pic = |frame, from| Slide { frame, from, span: 5.0, keep: false, opening: false };
    let all = vec![pic(10, 0), pic(200, 0), pic(400, 0), pic(600, 500), pic(800, 500)];
    // Positions 0 to 2 look alike, 3 and 4 too; the caller keeps the two pictures apart.
    let merged = talk::merge_same(&all, |a, b| all[a].from == all[b].from);
    assert_eq!(merged.iter().map(|m| (m.0, m.1.frame, m.1.from)).collect::<Vec<_>>(), vec![(2, 400, 0), (4, 800, 500)]);
    assert_eq!(merged[0].1.span, 15.0);
    assert_eq!(talk::merge_same(&all, |_, _| false).len(), 5);
}

#[test]
fn what_no_tile_shows_is_reported_as_runs() {
    let units = [(0, 9), (10, 19), (20, 29), (30, 39), (40, 49), (50, 59)];
    assert_eq!(talk::uncovered(&units, &[5, 45]), vec![(1, 3), (5, 5)]);
    assert!(talk::uncovered(&units, &[0, 10, 29, 30, 49, 59]).is_empty());
    assert_eq!(talk::uncovered(&units, &[]), vec![(0, 5)]);
    assert!(talk::uncovered(&[], &[3]).is_empty());
}

// ---- text ----

fn page(w: usize, h: usize) -> Rgb {
    let mut img = Rgb::new(w, h);
    fill(&mut img, 0, 0, w, h, PAPER);
    img
}

fn lines_of(img: &Rgb) -> Vec<TextLine> {
    talk::text_lines(&img.luma(), img.w, img.h)
}

#[test]
fn lines_of_text_are_found_with_their_height() {
    let mut img = page(960, 540);
    text(&mut img, 120, 150, 30.0, INK, "Reading small text in video");
    text(&mut img, 120, 300, 12.0, INK, "@retina_dev - a second, smaller line of text");
    let lines = lines_of(&img);
    assert_eq!(lines.len(), 2, "{lines:?}");
    // About the height of the lower-case letters: under the capital height, over half of it.
    assert!((16..=30).contains(&lines[0].height()) && (6..=12).contains(&lines[1].height()), "{lines:?}");
    assert!(lines[0].y0 >= 145 && lines[0].y1 <= 185 && lines[0].x0 >= 110, "{lines:?}");
    assert!(talk::prominent(&lines, 960, 540));
    assert_eq!(talk::small_text(&lines), Some(lines[1].height()));
    // Light text on a dark card is text too.
    let mut dark = Rgb::new(960, 540);
    fill(&mut dark, 0, 0, 960, 540, [24, 22, 20]);
    text(&mut dark, 100, 200, 26.0, [235, 235, 235], "Magic and Software");
    assert!(talk::prominent(&lines_of(&dark), 960, 540));
}

#[test]
fn textures_small_labels_and_blank_frames_are_not_a_title() {
    assert!(lines_of(&page(960, 540)).is_empty());
    // A dotted texture: edges everywhere, no clear ground around any band of them.
    let mut dots = Rgb::new(960, 540);
    for y in (0..540).step_by(5) {
        for x in (0..960).step_by(7) {
            fill(&mut dots, x + (y / 5 * 3) % 7, y, 2, 2, [240, 240, 240]);
        }
    }
    assert!(!talk::prominent(&lines_of(&dots), 960, 540), "{:?}", lines_of(&dots));
    // A name plate on a lectern: text, but not of a title's size.
    let mut plate = Rgb::new(960, 540);
    fill(&mut plate, 0, 0, 960, 540, [30, 30, 30]);
    fill(&mut plate, 600, 380, 120, 60, [200, 170, 110]);
    text(&mut plate, 612, 398, 7.0, INK, "HOTEL NAME");
    assert!(!talk::prominent(&lines_of(&plate), 960, 540), "{:?}", lines_of(&plate));
    // A frame too small to hold text.
    assert!(talk::text_lines(&[0; 100], 10, 10).is_empty());
}

#[test]
fn a_speaker_who_shifts_is_the_same_picture_and_a_new_caption_is_not() {
    let (w, h) = (160usize, 90usize);
    let base: Vec<u8> = (0..w * h).map(|i| if (i % w) < 100 { 230 } else { 40 }).collect();
    let mut shifted = base.clone();
    for y in 60..80 {
        shifted[y * w + 120..y * w + 132].fill(180);
    }
    assert!(!talk::differs(&base, &shifted, w, h));
    let mut caption = base.clone();
    for y in 10..40 {
        caption[y * w + 8..y * w + 92].fill(30);
    }
    assert!(talk::differs(&base, &caption, w, h));
    assert!(!talk::differs(&base, &base, w, h));
}

#[test]
fn a_slide_stands_for_itself_with_fewer_points_but_not_for_other_words() {
    // Three frames: two points; the same two and a third; two other points at the same
    // places and nearly as long.
    let draw = |points: &[&str]| {
        let mut img = page(960, 540);
        text(&mut img, 80, 60, 26.0, INK, "Settled, not sampled");
        for (k, p) in points.iter().enumerate() {
            text(&mut img, 100, 160 + 70 * k as i32, 14.0, INK, p);
        }
        let y = img.luma();
        let lines = talk::text_lines(&y, 960, 540);
        let shapes: Vec<talk::LineShape> = lines.iter().map(|l| talk::line_shape(&y, 960, l)).collect();
        (lines, shapes)
    };
    let two = draw(&["Show each picture once it has stopped", "Unpictured stretches are listed"]);
    let three = draw(&["Show each picture once it has stopped", "Unpictured stretches are listed", "A third point builds in"]);
    let other = draw(&["Shut down the server before it restarts", "Unanswered questions are logged"]);
    fn t(x: &(Vec<TextLine>, Vec<talk::LineShape>)) -> talk::Text<'_> {
        talk::Text { lines: &x.0, shapes: &x.1 }
    }
    assert_eq!((two.0.len(), three.0.len(), other.0.len()), (3, 4, 3));
    assert!(talk::text_kept(t(&two), t(&two)) && talk::text_kept(t(&two), t(&three)));
    assert!(!talk::text_kept(t(&three), t(&two)), "a slide with fewer points does not show the last one");
    assert!(!talk::text_kept(t(&two), t(&other)), "other words at the same places are another slide");
    // A built-up slide stands for the earlier one even after a step, with a fifth of the
    // picture changed; the same text does with a tenth changed (the speaker moved).
    assert!(talk::stands_for(t(&two), t(&three), 0.2, false) && !talk::stands_for(t(&two), t(&three), 0.4, false));
    assert!(talk::stands_for(t(&two), t(&two), 0.08, false) && !talk::stands_for(t(&two), t(&two), 0.2, false));
    assert!(!talk::stands_for(t(&two), t(&other), 0.02, false));
    // Frames without text: only within one picture, and only when they look alike.
    let none = talk::Text { lines: &[], shapes: &[] };
    assert!(talk::stands_for(none, none, 0.01, true) && !talk::stands_for(none, none, 0.01, false) && !talk::stands_for(none, none, 0.2, true));
}

#[test]
fn a_title_card_has_a_title_and_few_lines() {
    let line = |y: u32, x1: u32| TextLine { y0: y, y1: y + 12, x0: 40, x1 };
    let title = TextLine { y0: 130, y1: 152, x0: 100, x1: 500 };
    assert!(!talk::title_card(&[line(20, 500), line(150, 300)], 960, 540));
    let mut lines = vec![title, line(200, 300)];
    assert!(talk::title_card(&lines, 960, 540));
    lines.extend((0..5).map(|k| line(240 + 30 * k, 400)));
    assert!(talk::prominent(&lines, 960, 540) && !talk::title_card(&lines, 960, 540));
    assert!(!talk::title_card(&[line(200, 100)], 960, 540));
}

// ---- analyze on a talk ----

const SLIDES: [(&str, &str); 5] = [
    ("Why frames go missing", "Sampling at a fixed rate steps over short states"),
    ("Cuts are not slides", "A slide changes beside the speaker without a cut"),
    ("Settled, not sampled", "Show each picture once it has stopped changing"),
    ("Say what was not seen", "Unpictured stretches are listed, never guessed"),
    ("Thanks", "Questions to the address on the title card"),
];

/// 36 s at 30 fps, 640x360: a camera shot (0-3 s), a title card (3-5 s), four slides beside
/// a speaker who keeps moving (5-24 s, a change every 4.75 s), ten shots of 0.3 s (24-27 s),
/// a last slide (27-36 s).
fn draw_talk(f: u32, img: &mut Rgb) {
    let (w, h) = (img.w, img.h);
    let t = f as f64 / 30.0;
    if t < 3.0 {
        fill(img, 0, 0, w, h, [18, 16, 20]);
        fill(img, 200 + (f as usize * 3) % 120, 90, 70, 200, [190, 170, 150]);
        fill(img, 300, 250, 200, 110, [120, 80, 40]);
    } else if t < 5.0 {
        fill(img, 0, 0, w, h, PAPER);
        text(img, 150, 140, 20.0, INK, "Reading small text in video");
        text(img, 240, 220, 11.0, INK, "@retina_dev");
    } else if !(24.0..27.0).contains(&t) {
        let k = if t >= 27.0 { 4 } else { (((t - 5.0) / 4.75) as usize).min(3) };
        fill(img, 0, 0, w, h, [14, 14, 18]);
        fill(img, 16, 16, 440, 328, PAPER);
        text(img, 40, 60, 18.0, INK, SLIDES[k].0);
        text(img, 40, 130, 9.0, INK, SLIDES[k].1);
        // The speaker's inset: never still.
        fill(img, 472, 200, 152, 144, [40, 36, 44]);
        fill(img, 500 + (f as usize * 2) % 70, 230, 34, 90, [200, 180, 160]);
    } else {
        let k = ((t - 24.0) / 0.3) as usize;
        let c = [[200, 40, 40], [40, 160, 60], [40, 70, 200], [220, 200, 40], [20, 20, 20]][k % 5];
        fill(img, 0, 0, w, h, c);
        fill(img, 40 + 50 * (k % 10), 60, 120, 200, [250 - c[0], 250 - c[1], 250 - c[2]]);
    }
}

fn talk_video() -> &'static Path {
    static P: OnceLock<PathBuf> = OnceLock::new();
    P.get_or_init(|| {
        let p = tmp("talk", "video").join("talk.mp4");
        encode_av(&p, 640, 360, 30, 1080, draw_talk, None);
        p
    })
}

fn strs(v: &Value) -> Vec<String> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_str().map(String::from)).collect()
}

fn nums(v: &Value) -> Vec<f64> {
    v.as_array().into_iter().flatten().filter_map(|x| x.as_f64()).collect()
}

/// The title's tile is on a sheet that `read_first` lists, at a frame inside `[from, to]`.
fn assert_title_is_read_first(m: &Value, from: f64, to: f64) {
    let tw = &m["title_window"];
    assert!(tw.is_object(), "no title_window: {}", m["notes"]);
    let t = tw["t_s"].as_f64().unwrap();
    assert!(t >= from && t <= to, "title_window at {t}, expected {from}..{to}");
    assert!(tw["start_s"].as_f64().unwrap() <= t && tw["end_s"].as_f64().unwrap() >= t, "{tw}");
    let first = strs(&m["read_first"]);
    let sheet = tw["sheet"].as_str().expect("the title's tile is on a sheet");
    assert!(first.iter().any(|f| f == sheet), "{sheet} is not in read_first {first:?}");
    let entry = m["sheets"].as_array().unwrap().iter().find(|s| s["file"] == sheet).unwrap();
    let k = tw["tile"].as_u64().unwrap() as usize - 1;
    assert_eq!(entry["tiles_frames"][k], tw["frame"], "{entry}");
    assert_eq!(entry["kind"], "slides");
    assert!(Path::new(m["out_dir"].as_str().unwrap()).join(sheet).exists());
}

#[test]
fn a_talk_gets_its_title_card_and_every_slide_in_read_first() {
    let out = tmp("talk", "default");
    let m = json(&["analyze", s(talk_video()), "--out", s(&out), "--json"]);
    assert_eq!(m["profile"], "talk", "{}", m["summary"]);
    // The card that is up from 3 s to 5 s, between a camera shot and the first slide.
    assert_title_is_read_first(&m, 3.0, 5.0);
    assert!((m["title_window"]["start_s"].as_f64().unwrap() - 3.0).abs() < 0.05, "{}", m["title_window"]);
    let sheets = m["sheets"].as_array().unwrap();
    assert!(sheets.iter().all(|s| s["kind"] == "slides"), "{sheets:?}");
    // The overview is recommended, and what is recommended costs no more than one FFmpeg
    // scene sheet of this video (sixteen tiles of 390x220: 1560x880 pixels, 1830 tokens).
    let first = strs(&m["read_first"]);
    assert_eq!(sheets[0]["part"], "overview");
    assert!(first.len() <= 4 && first.contains(&sheets[0]["file"].as_str().unwrap().to_string()), "{first:?}");
    assert!(sheets.iter().skip(1).all(|s| s["part"] == "more" && !first.contains(&s["file"].as_str().unwrap().to_string())), "{sheets:?}");
    let cost = |f: &String| {
        m["sheets"].as_array().unwrap().iter().chain(m["images"].as_array().unwrap()).find(|i| i["file"] == f.as_str()).unwrap()["tokens"].as_u64().unwrap()
    };
    assert_eq!(first.iter().map(cost).sum::<u64>(), m["tokens"]["read_first"].as_u64().unwrap());
    assert!(m["tokens"]["read_first"].as_u64().unwrap() <= 1830, "{}", m["tokens"]);
    assert!(sheets[0]["tiles_t_s"].as_array().unwrap().len() <= 16);
    // One settled tile per slide: each slide change (9.75, 14.5, 19.25 s) and the last slide
    // (27 s) starts a picture that some tile shows, and the tile says since when.
    let tiles: Vec<f64> = sheets.iter().flat_map(|s| nums(&s["tiles_t_s"])).collect();
    let from: Vec<f64> = sheets.iter().flat_map(|s| nums(&s["tiles_from_s"])).collect();
    assert_eq!(tiles.len(), from.len());
    for (a, b) in [(5.0, 9.75), (9.75, 14.5), (14.5, 19.25), (19.25, 24.0), (27.0, 36.0)] {
        let k = tiles.iter().position(|t| *t > a && *t < b).unwrap_or_else(|| panic!("no tile in {a}..{b}: {tiles:?}"));
        assert!((from[k] - a).abs() < 0.2, "the tile at {} says its slide appeared at {}, not {a}", tiles[k], from[k]);
        assert!(tiles[k] - a >= 0.25, "the tile at {} is not settled after the change at {a}", tiles[k]);
    }
    // The camera shot before the title is there as well (shots and slides together).
    assert!(tiles.iter().any(|t| *t < 3.0), "{tiles:?}");
    assert!(m["summary"].as_str().unwrap().contains("slide change"), "{}", m["summary"]);
    assert!(m["tokens"]["estimated"].as_u64().unwrap() <= m["tokens"]["budget_effective"].as_u64().unwrap());
    for sh in sheets {
        assert!(sh["tile_scale"].as_f64().unwrap() > 0.0);
    }
}

#[test]
fn brief_exposes_title_tile_times_and_coverage_without_reading_the_index() {
    let dir = tmp("talk", "brief");
    let b = json(&["analyze", s(talk_video()), "--out", s(&dir), "--json", "--brief", "--budget-tokens", "1600"]);
    let disk: Value = serde_json::from_slice(&std::fs::read(dir.join("manifest.json")).unwrap()).unwrap();
    for k in ["read_first", "coverage", "uncovered", "title_window"] {
        assert_eq!(b[k], disk[k]);
    }
    assert!(!b["uncovered"].as_array().unwrap().is_empty());
    assert_eq!(b["image_tokens"], disk["tokens"]["read_first"]);
    let window = &b["title_window"];
    let sheet = window["sheet"].as_str().unwrap();
    let tile = window["tile"].as_u64().unwrap() as usize - 1;
    assert_eq!(b["times_s"][sheet][tile], disk["sheets"][0]["tiles_t_s"][tile]);
    assert_eq!(b["from_s"][sheet][tile], 3.0);
}

#[test]
fn fixed_cost_keeps_a_full_overview_in_one_image() {
    let m = json(&["analyze", s(talk_video()), "--out", s(&tmp("talk", "fixed")), "--json", "--cost-model", "fixed"]);
    assert_title_is_read_first(&m, 3.0, 5.0);
    assert_eq!(m["tokens"]["read_first"], 258);
    assert_eq!(m["sheets"][0]["tiles_t_s"].as_array().unwrap().len(), 16);
    assert!(m["sheets"][0]["tile_scale"].as_f64().unwrap() > 0.5);
}

#[test]
fn what_a_talk_sheet_leaves_out_is_listed_and_the_title_is_kept() {
    let out = tmp("talk", "small");
    let m = json(&["analyze", s(talk_video()), "--out", s(&out), "--json", "--budget-tokens", "1600"]);
    assert_eq!(m["profile"], "talk");
    assert_title_is_read_first(&m, 3.0, 5.0);
    let cov = &m["coverage"];
    assert_eq!(cov["unit"], "pictures", "{m}");
    let (pictured, total) = (cov["pictured"].as_u64().unwrap(), cov["total"].as_u64().unwrap());
    assert!(pictured < total && pictured > 0, "{cov}");
    let gaps = m["uncovered"].as_array().unwrap();
    assert!(!gaps.is_empty() && gaps.len() <= 8);
    let tiles: Vec<f64> = m["sheets"].as_array().unwrap().iter().flat_map(|s| nums(&s["tiles_t_s"])).collect();
    let mut listed = 0;
    for g in gaps {
        let (a, b) = (g["start_s"].as_f64().unwrap(), g["end_s"].as_f64().unwrap());
        assert!(a < b && g["pictures"].as_u64().unwrap() >= 1, "{g}");
        assert!(!tiles.iter().any(|t| *t >= a && *t < b - 0.005), "a tile lies inside the uncovered stretch {g}: {tiles:?}");
        listed += g["pictures"].as_u64().unwrap();
    }
    assert!(listed <= total - pictured);
    let notes = strs(&m["notes"]).join(" ");
    assert!(notes.contains("have no tile") && notes.contains("Nothing is known"), "{notes}");
    assert!(m["tokens"]["estimated"].as_u64().unwrap() <= 1600);
}

#[test]
fn the_profile_can_be_forced_either_way() {
    // `--profile ui` on the talk: steady states, no talk layout.
    let m = json(&["analyze", s(talk_video()), "--out", s(&tmp("talk", "as_ui")), "--json", "--profile", "ui"]);
    assert_eq!(m["profile"], "ui");
    assert!(m["title_window"].is_null());
    assert!(m["sheets"].as_array().unwrap().iter().all(|s| s["kind"] != "slides"));
    // `--profile talk` on a recording without a cut: slides, and no invented title.
    let plain = tmp("talk", "plain").join("plain.mp4");
    encode_av(&plain, 320, 184, 30, 150, common::bar, None);
    let m = json(&["analyze", s(&plain), "--out", s(&tmp("talk", "forced")), "--json", "--profile", "talk"]);
    assert_eq!(m["profile"], "talk");
    assert!(m["title_window"].is_null(), "{}", m["title_window"]);
    assert!(strs(&m["notes"]).join(" ").contains("do not infer one"), "{}", m["notes"]);
    assert!(!strs(&m["read_first"]).is_empty());
}

/// A slide with a heading and six points, as in the middle of a talk.
fn full_slide(img: &mut Rgb, k: usize) {
    let (w, h) = (img.w, img.h);
    fill(img, 0, 0, w, h, PAPER);
    text(img, 40, 30, 18.0, INK, ["Measured on real footage", "What the detector misses", "Costs per image", "Open questions"][k % 4]);
    for j in 0..6 {
        text(img, 60, 80 + 40 * j, 10.0, INK, &format!("point {} of slide {}: a line of body text", j + 1, k + 1));
    }
}

#[test]
fn a_clip_from_the_middle_of_a_talk_has_no_title_window() {
    // Three full slides, a second of camera, a fourth slide: no card anywhere.
    let p = tmp("talk", "midway").join("midway.mp4");
    encode_av(
        &p,
        640,
        360,
        30,
        660,
        |f, img| match f {
            0..=449 => full_slide(img, (f / 150) as usize),
            450..=479 => {
                fill(img, 0, 0, 640, 360, [18, 16, 20]);
                fill(img, 200 + (f as usize * 3) % 120, 90, 70, 200, [190, 170, 150]);
            }
            _ => full_slide(img, 3),
        },
        None,
    );
    let m = json(&["analyze", s(&p), "--out", s(&tmp("talk", "midway_out")), "--json", "--profile", "talk"]);
    assert!(m["title_window"].is_null(), "{}", m["title_window"]);
    assert!(!m["images"].as_array().unwrap().iter().any(|i| i["kind"] == "title"));
    let notes = strs(&m["notes"]).join(" ");
    assert!(notes.contains("may start mid-talk"), "{notes}");
    assert_eq!(m["sheets"][0]["kind"], "slides");
}

#[test]
fn a_long_screen_recording_gets_an_overview_first() {
    // No cut, eighty screens that settle (a panel that is replaced every two seconds): more
    // steady states than one sheet has tiles.
    let p = tmp("talk", "screens").join("screens.mp4");
    encode_av(
        &p,
        320,
        184,
        30,
        4800,
        |f, img| {
            let k = (f / 60) as usize;
            fill(img, 0, 0, 320, 184, [36, 38, 44]);
            fill(img, 20, 20 + 6 * (k % 20), 60 + 8 * (k % 9), 30, [200, 200, 210]);
            fill(img, 200, 30 + 5 * ((k * 7) % 20), 80, 16, [90, 160, 220]);
        },
        None,
    );
    let m = json(&["analyze", s(&p), "--out", s(&tmp("talk", "screens_out")), "--json"]);
    assert_eq!(m["profile"], "ui", "{}", m["summary"]);
    let sheets = m["sheets"].as_array().unwrap();
    assert_eq!((sheets[0]["kind"].as_str(), sheets[0]["part"].as_str()), (Some("states"), Some("overview")), "{sheets:?}");
    assert!(sheets[0]["tiles_t_s"].as_array().unwrap().len() <= 16);
    let total: usize = sheets.iter().map(|s| s["tiles_t_s"].as_array().unwrap().len()).sum();
    assert!(total > 16, "{total} tiles for eighty screens");
    // It is not a talk: nothing is said about a title.
    assert!(m["title_window"].is_null() && !strs(&m["notes"]).join(" ").contains("title_window"));
    let first = strs(&m["read_first"]);
    assert_eq!(first[0], sheets[0]["file"].as_str().unwrap());
}

#[test]
fn shot_sheets_say_which_shots_have_no_tile() {
    // 40 shots of half a second in a video that is not a talk: one sheet fits the budget.
    let p = tmp("talk", "shots").join("shots.mp4");
    encode_av(
        &p,
        320,
        184,
        30,
        600,
        |f, img| {
            let k = (f / 15) as usize;
            fill(img, 0, 0, 320, 184, [(k * 97 % 256) as u8, (k * 57 % 256) as u8, (k * 31 % 256) as u8]);
            fill(img, (f as usize * 5) % 280, 20 + (k * 13) % 100, 40, 60, [255 - (k * 97 % 256) as u8, 200, 60]);
        },
        None,
    );
    let m = json(&["analyze", s(&p), "--out", s(&tmp("talk", "shots_out")), "--json", "--budget-tokens", "3500", "--profile", "general"]);
    // With room and a talk layout, the same forty shots need three recommended pages.
    let brief = json(&["analyze", s(&p), "--out", s(&tmp("talk", "dense")), "--profile", "talk", "--budget-tokens", "12000", "--json", "--brief"]);
    let pages = brief["times_s"].as_object().unwrap();
    assert_eq!(pages.len(), 3);
    assert_eq!(pages.values().map(|v| v.as_array().unwrap().len()).sum::<usize>(), 40);
    // Whatever overview was chosen, a unit without a tile is counted and listed.
    let kind = m["sheets"][0]["kind"].as_str().unwrap_or("").to_string();
    let shown: usize = m["sheets"].as_array().unwrap().iter().map(|s| s["tiles_t_s"].as_array().unwrap().len()).sum();
    let total = m["shots"].as_array().unwrap().len();
    assert_eq!(total, 40, "{}", m["summary"]);
    if kind == "shots" {
        assert!(shown < total, "{shown} tiles for {total} shots in 3500 tokens");
        assert_eq!(m["coverage"]["unit"], "shots", "{m}");
        assert_eq!(m["coverage"]["total"].as_u64().unwrap() as usize, total);
        assert!(m["coverage"]["pictured"].as_u64().unwrap() as usize <= shown);
        let gaps = m["uncovered"].as_array().unwrap();
        assert!(!gaps.is_empty() && gaps.iter().all(|g| g["shots"].as_u64().unwrap() >= 1 && g["start_s"].as_f64() < g["end_s"].as_f64()), "{gaps:?}");
        assert!(strs(&m["notes"]).join(" ").contains("shots have no tile"), "{}", m["notes"]);
    } else {
        assert!(m["coverage"].is_null() || m["coverage"]["unit"] == kind, "{}", m["coverage"]);
    }
}

/// The conference talk of the blind A/B (289 s, 640x480): its title card is up from 17.3 s
/// to 19.0 s, after a cut, in a shot that lasts until 57.7 s. Retina 0.6 pictured that shot
/// at 31.4 s and the agent reported no title. Not in the repository: set `RETINA_BLIND_TALK`
/// to the file to run this.
#[test]
fn the_blind_talk_shows_its_title_card_first() {
    let Some(video) = std::env::var_os("RETINA_BLIND_TALK").map(PathBuf::from) else {
        eprintln!("skipped: RETINA_BLIND_TALK is not set");
        return;
    };
    let m = json(&["analyze", s(&video), "--out", s(&tmp("talk", "blind")), "--json"]);
    assert_eq!(m["profile"], "talk");
    assert_title_is_read_first(&m, 17.3, 19.0);
    assert_eq!(strs(&m["read_first"])[0], "sheet_01_slides.png");
    // A cut-heavy demo needs several pages. Its first page still includes
    // the opening and later pages are recommended within the four-file limit.
    let first = nums(&m["sheets"][0]["tiles_t_s"]);
    assert!(first.iter().filter(|t| **t > 19.0 && **t < 60.0).count() >= 4, "{first:?}");
    let recommended = strs(&m["read_first"]);
    assert!(recommended.len() <= 4 && m["sheets"].as_array().unwrap().len() >= 3);
    for page in m["sheets"].as_array().unwrap() {
        assert!(recommended.iter().any(|f| page["file"] == *f));
    }
    assert!(m["tokens"]["read_first"].as_u64().unwrap() <= 4 * 2429, "{}", m["tokens"]);
    // The live demo's burst of short shots is thinned, and the manifest says so.
    assert_eq!(m["coverage"]["unit"], "pictures");
    assert!(m["tokens"]["estimated"].as_u64().unwrap() <= 12000);
}
