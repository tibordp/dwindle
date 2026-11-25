//! Both sides of the socket, in one process: all but the exec.

use std::sync::Mutex;
use std::sync::mpsc::{self, Receiver};

use dwindle_ui::component::{Component, Update, component};
use dwindle_ui::compositor::LayerId;
use dwindle_ui::geom::Point;
use dwindle_ui::input::TouchPhase;
use dwindle_ui::widgets::button;

use super::*;

const WIDTH: i32 = 400;
const HEIGHT: i32 = 300;
const WAIT: Duration = Duration::from_secs(10);

struct GoHome;

impl Component for GoHome {
    type State = ();
    type Msg = Request;
    type Out = Request;

    fn update(&self, _: &mut (), request: Request) -> Update<Request, Request> {
        Update::emit(request)
    }

    fn view(&self, _: &()) -> Element<Request> {
        button("Home").on_press(Request::Home).into()
    }
}

/// The host's side of a socket, and the far end for an app.
struct Host {
    surface: SharedSurface,
    tell: tmpsc::UnboundedSender<Vec<u8>>,
    messages: Receiver<Msg>,
    hearing: tokio::task::JoinHandle<Option<String>>,
    app_socket: OwnedFd,
    app_buffer: Buffer,
}

fn who() -> Who {
    Who::App(LayerId::default())
}

fn host() -> Host {
    let surface: SharedSurface = Arc::new(Mutex::new(Surface::new(WIDTH, HEIGHT, 255)));
    let (file, buffer) = Buffer::in_file("/tmp", WIDTH, HEIGHT).unwrap();
    let app_buffer = Buffer::map(file.as_raw_fd(), WIDTH, HEIGHT).unwrap();
    let (ours, app_socket) = socket_pair().unwrap();
    let (from, to) = stream(ours).unwrap().into_split();
    let (tell, to_send) = tmpsc::unbounded_channel();
    tokio::spawn(write_out(to, to_send));
    let (tx, messages) = mpsc::channel();
    let hearing = {
        let (surface, tell) = (surface.clone(), tell.downgrade());
        tokio::spawn(async move { hear(who(), from, &surface, &buffer, &tell, &tx).await })
    };
    Host { surface, tell, messages, hearing, app_socket, app_buffer }
}

async fn next(messages: &Receiver<Msg>) -> Msg {
    for _ in 0..WAIT.as_millis() {
        if let Ok(msg) = messages.try_recv() {
            return msg;
        }
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
    panic!("nothing came");
}

#[test]
fn a_buffer_cant_be_made_shorter_or_longer() {
    let (fd, buffer) = Buffer::create(WIDTH, HEIGHT).unwrap();
    let length = libc::off_t::from(WIDTH * HEIGHT);
    for size in [0, length - 1, length + 1] {
        let result = unsafe { libc::ftruncate(fd.as_raw_fd(), size) };
        assert_eq!((result, io::Error::last_os_error().raw_os_error()), (-1, Some(libc::EPERM)), "to {size}");
    }
    // Writing to it is fine: it's the app's to paint.
    unsafe { buffer.at(WIDTH - 1, HEIGHT - 1).write(7) };
}

#[test]
fn messages_come_out_as_they_went_in() {
    let to = ToApp::Pasted(7, "pasted".into());
    assert_eq!(wire::decode::<ToApp>(&encode(&to)[4..]).unwrap(), to);
    let from = FromApp::Present { damage: vec![(Rect::new(1, 2, 3, 4), Kind::Motion)], purpose: Some(Purpose::Url) };
    assert_eq!(wire::decode::<FromApp>(&encode(&from)[4..]).unwrap(), from);
}

#[test]
fn an_app_asks_only_for_what_is_for_apps() {
    assert_eq!(request_to_message(Request::Home), Some(FromApp::Home));
    assert_eq!(request_to_message(Request::Open("files")), Some(FromApp::Open("files".into())));
    for request in [Request::Reboot, Request::PowerOff, Request::Recovery, Request::PowerMenu, Request::CancelPower, Request::Lock, Request::Reopen, Request::Choose(0), Request::ChooseNone] {
        assert_eq!(request_to_message(request), None);
    }
}

#[test]
fn an_unknown_app_opens_nothing() {
    assert!(message_to_host(who(), FromApp::Open("no such app".into())).is_none());
}

#[tokio::test(flavor = "multi_thread")]
async fn a_tree_paints_takes_touches_and_asks_across_the_socket() {
    let Host { surface, tell, messages, hearing, app_socket, app_buffer } = host();
    let app = tokio::spawn(run_tree(component(GoHome), stream(app_socket).unwrap(), app_buffer));

    let Msg::Present { damage, .. } = next(&messages).await else { panic!("it should present first") };
    assert!(!damage.is_empty());
    assert!(surface.lock().unwrap().pixels.iter().any(|p| *p != 255), "the frame should have come through");

    for phase in [TouchPhase::Down, TouchPhase::Up] {
        tell.send(encode(&ToApp::Touch(Touch { finger: 0, at: Point::new(30, 30), phase }))).unwrap();
    }
    loop {
        match next(&messages).await {
            Msg::Present { .. } => {}
            Msg::System(Request::Home) => break,
            _ => panic!("that wasn't asked for"),
        }
    }

    // Closing the socket asks it to stop.
    drop(tell);
    tokio::time::timeout(WAIT, app).await.expect("it should stop").unwrap();
    assert_eq!(tokio::time::timeout(WAIT, hearing).await.unwrap().unwrap(), None);
}

/// Writes `bytes` to the host from an app's end of the socket.
async fn say(socket: OwnedFd, bytes: &[u8]) {
    let (_, mut to) = stream(socket).unwrap().into_split();
    to.write_all(bytes).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn rectangles_off_the_screen_go_no_further() {
    let Host { surface, messages, hearing, app_socket, app_buffer, .. } = host();
    let mut frame = Surface::new(WIDTH, HEIGHT, 0);
    frame.pixels[0] = 9;
    app_buffer.write(&frame, Rect::new(-50, -50, 100_000, 100_000));
    let damage = vec![(Rect::new(-50, -50, 100_000, 100_000), Kind::Full), (Rect::new(WIDTH + 5, 0, 10, 10), Kind::Full), (Rect::new(10, 10, -5, 3), Kind::Full)];
    say(app_socket, &encode(&FromApp::Present { damage, purpose: None })).await;

    let Msg::Present { damage, .. } = next(&messages).await else { panic!("it should present") };
    assert_eq!(damage, [(Rect::new(0, 0, WIDTH, HEIGHT), Kind::Full)]);
    assert_eq!(surface.lock().unwrap().pixels, frame.pixels);
    assert_eq!(tokio::time::timeout(WAIT, hearing).await.unwrap().unwrap(), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn nonsense_is_said_to_be_nonsense() {
    for bytes in [&[2, 0, 0, 0, 0xff, 0xff][..], &u32::MAX.to_le_bytes()[..]] {
        let Host { hearing, app_socket, .. } = host();
        say(app_socket, bytes).await;
        assert!(tokio::time::timeout(WAIT, hearing).await.unwrap().unwrap().is_some(), "{bytes:?}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn nothing_more_is_presented_until_the_last_is_taken() {
    let (_file, buffer) = Buffer::in_file("/tmp", WIDTH, HEIGHT).unwrap();
    let (outgoing, _sent) = tmpsc::unbounded_channel();
    let mut link = ToHost { buffer, outgoing, waiting: false };
    assert!(Link::ready(&link));
    assert!(Link::present(&mut link, &Surface::new(WIDTH, HEIGHT, 0), vec![], None));
    assert!(!Link::ready(&link));
    Link::taken(&mut link);
    assert!(Link::ready(&link));
}
