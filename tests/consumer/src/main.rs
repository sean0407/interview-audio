use std::sync::Arc;
use std::time::{Duration, Instant};

use interview_audio::engine::{Line, Script, What, fake, voice};
use interview_audio::{Engine, Event, Input, Lang, Session, Span, Speaker};

/// What an app holds on to; on a Mac it takes the real one.
#[allow(dead_code)]
struct App {
    engine: Arc<dyn Engine>,
    session: Option<Session>,
}

#[cfg(target_os = "macos")]
#[allow(dead_code)]
fn real() -> App {
    App { engine: interview_audio::engine::apple(), session: None }
}

/// The app's choices; nothing is opened here.
#[allow(dead_code)]
fn inputs(mic: Option<String>) -> [Input; 2] {
    [Input::Call { mic: mic.clone() }, Input::Room { mic }]
}

fn main() -> interview_audio::Result<()> {
    let says = |speaker, at, text: &str| Line { speaker, lang: Lang::EnUs, at, what: What::Final(text.into(), Span { start: at - 0.5, end: at }) };
    let engine = fake(Script { lines: vec![says(Speaker::Theirs, 1.0, "tell me about yourself"), says(Speaker::Mine, 2.0, "I write software")], ..Script::default() });
    let input = Input::Samples { theirs: voice(Speaker::Theirs, 3.0), mine: voice(Speaker::Mine, 3.0), realtime: false };
    let mut app = App { engine, session: None };
    app.session = Some(Session::start(input, Lang::EnUs, app.engine.clone())?);
    let session = app.session.take().unwrap();
    let (mut got, t) = (vec![], Instant::now());
    while got.iter().filter(|e| matches!(e, Event::Final { .. })).count() < 2 && t.elapsed() < Duration::from_secs(20) {
        got.extend(session.events().recv_timeout(Duration::from_millis(100)));
    }
    got.extend(session.stop());
    for e in &got {
        match e {
            Event::Final { speaker, text, .. } => println!("{speaker:?}: {text}"),
            Event::Stopped => println!("stopped"),
            _ => {}
        }
    }
    Ok(())
}
