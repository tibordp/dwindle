//! The apps that run in processes of their own. Nothing here can name anything of PID 1's:
//! everything they use of the system comes through `dwindle-api`, and only the parts they
//! import.

pub mod browser;
pub mod calculator;
pub mod calendar;
pub mod chess;
pub mod files;
pub mod minesweeper;
pub mod music;
pub mod notes;
pub mod paper;
pub mod qr;
pub mod sketch;
pub mod snake;
pub mod sudoku;
pub mod terminal;
pub mod twenty48;
pub mod weather;
pub mod widgets;

use std::future::Future;
use std::time::Duration;

use dwindle_api::changes;
use dwindle_api::clock;
use dwindle_api::power::Timer;
use dwindle_ui::component::Task;
use tokio::sync::broadcast::error::RecvError;

/// Changes tend to come in bursts (USB coming up is a link, an address
/// and a charger change); wait this long for the rest before looking.
const SETTLE: Duration = Duration::from_millis(300);

/// `msg`, at the next half minute or after a change, whichever comes first.
///
/// Changes count from this call, not from when the task starts, so call it before
/// reading the state shown: one coming after the read then isn't missed.
pub fn later<M: Send + 'static>(timer: &'static str, msg: M) -> Task<M> {
    let change = next_change();
    Task::future(async move {
        // Lazy: the page needn't be right while nobody can see it, and
        // looking again is no reason to stay awake or keep the light up.
        let into = clock::now().rem_euclid(30) as u64;
        let half_minute = Timer::new(timer).after(Duration::from_secs(30 - into));
        tokio::select! {
            _ = half_minute => {}
            () = change => {}
        }
        msg
    })
}

/// The first change from this call on, and the rest of its burst.
fn next_change() -> impl Future<Output = ()> + Send + 'static {
    let mut changes = changes::subscribe();
    async move {
        loop {
            match changes.recv().await {
                Ok(_) | Err(RecvError::Lagged(_)) => break,
                Err(RecvError::Closed) => std::future::pending::<()>().await,
            }
        }
        tokio::time::sleep(SETTLE).await;
    }
}
