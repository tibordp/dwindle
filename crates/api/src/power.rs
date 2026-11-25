//! `dwindle:power`: staying awake, and being woken.

use std::future::Future;
use std::ops::BitOr;
use std::pin::Pin;
use std::task::{Context, Poll};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::client::{Handle, Pending, client};

pub const NAME: &str = "dwindle:power@0.1";
/// `(handle, name, needs) -> ()`, at once. These three are told, not asked: see
/// [`crate::client::Client::tell`].
pub const HOLD: u16 = 0;
/// `(handle, needs) -> ()`, at once.
pub const SET_NEEDS: u16 = 1;
/// `(handle, name, delay, wakes, slack, limit) -> bool`: when it's time, and whether it woke
/// the system, which the handle then keeps up, for `limit` at most if there's one.
pub const TIMER: u16 = 2;
/// `(handle, limit) -> ()`, at once. No limit is none: only letting go lets go.
pub const AT_MOST: u16 = 3;

/// How long the hold that comes with a wake lasts unless its timer says otherwise: a wake
/// nobody's looking at shouldn't be kept up for good by an app that's stuck.
pub const WAKE_LIMIT: Duration = Duration::from_secs(60);

/// The needs a hold puts to the controller. Idle, the system dims the light, then locks the
/// screen, then sleeps; the first three each stop it a step further up, and the power button
/// sleeps it all the same. [`Needs::keep_running`] stops even the button: it locks the screen
/// instead, and the system sleeps once that's let go.
///
/// An app's `awake`, `screen` and `light` count only while it's in front; the rest count
/// wherever it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Needs {
    /// No sleeping when idle. The screen still locks.
    pub awake: bool,
    /// No locking the screen when idle, nor sleeping: for someone using the screen from
    /// elsewhere, over VNC. The light still dims.
    pub screen: bool,
    /// No dimming the frontlight when idle, locking the screen, nor sleeping.
    pub light: bool,
    /// Wi-Fi power saving off: replies in milliseconds instead of a
    /// beacon interval or two.
    pub low_latency: bool,
    /// No sleeping at all: the power button locks the screen instead, and the system sleeps
    /// once this is let go. For what the user wants to go on while nobody's looking at the
    /// screen, such as music playing, and only while it does.
    pub keep_running: bool,
    /// The CPU at its top speed, which keeps the memory bus fast too: for work that has to
    /// keep up with a clock, such as a Bluetooth audio stream, which the UART can't carry at
    /// the bus's low frequency.
    pub fast_cpu: bool,
}

impl Needs {
    pub const NOTHING: Needs = Needs { awake: false, screen: false, light: false, low_latency: false, keep_running: false, fast_cpu: false };
    pub const AWAKE: Needs = Needs { awake: true, ..Needs::NOTHING };
    pub const SCREEN: Needs = Needs { screen: true, ..Needs::NOTHING };
    pub const LIGHT: Needs = Needs { light: true, ..Needs::NOTHING };
    pub const LOW_LATENCY: Needs = Needs { low_latency: true, ..Needs::NOTHING };
    pub const KEEP_RUNNING: Needs = Needs { keep_running: true, ..Needs::NOTHING };
    pub const FAST_CPU: Needs = Needs { fast_cpu: true, ..Needs::NOTHING };

    /// Whether this stops an idle sleep.
    pub fn stops_idle_sleep(&self) -> bool {
        self.awake || self.screen || self.light || self.keep_running
    }

    /// Whether this stops the screen locking when idle.
    pub fn stops_idle_lock(&self) -> bool {
        self.screen || self.light
    }

    /// Without what counts only while its app is in front.
    pub fn in_the_background(self) -> Needs {
        Needs { awake: false, screen: false, light: false, ..self }
    }
}

impl BitOr for Needs {
    type Output = Needs;

    fn bitor(self, o: Needs) -> Needs {
        Needs {
            awake: self.awake || o.awake,
            screen: self.screen || o.screen,
            light: self.light || o.light,
            low_latency: self.low_latency || o.low_latency,
            keep_running: self.keep_running || o.keep_running,
            fast_cpu: self.fast_cpu || o.fast_cpu,
        }
    }
}

impl std::fmt::Display for Needs {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let names = [
            (self.keep_running, "keep-running"),
            (self.awake, "awake"),
            (self.screen, "screen"),
            (self.light, "light"),
            (self.low_latency, "low-latency"),
            (self.fast_cpu, "fast-cpu"),
        ];
        let names: Vec<&str> = names.iter().filter(|(on, _)| *on).map(|(_, n)| *n).collect();
        f.write_str(if names.is_empty() { "nothing" } else { "" })?;
        f.write_str(&names.join(" "))
    }
}

/// While this lives, the system meets this app's [`Needs`].
///
/// Taking one, and setting its needs, waits for nothing: the system is told, in order
/// with everything else it's told, and has it before anything asked of it afterwards.
#[must_use = "a hold is released as soon as it is dropped"]
pub struct Hold {
    handle: Handle,
    needs: Needs,
}

/// A hold that asks for nothing yet.
pub fn hold(name: impl Into<String>) -> Hold {
    let handle = client().handle();
    client().tell(NAME, HOLD, &(handle.id(), name.into(), Needs::NOTHING));
    Hold { handle, needs: Needs::NOTHING }
}

impl Hold {
    pub fn needs(&self) -> Needs {
        self.needs
    }

    pub fn set(&mut self, needs: Needs) {
        if needs != self.needs {
            self.needs = needs;
            client().tell(NAME, SET_NEEDS, &(self.handle.id(), needs));
        }
    }

    fn with(mut self, needs: Needs) -> Hold {
        self.set(self.needs | needs);
        self
    }

    /// No sleeping when idle, while the app is in front.
    pub fn awake(self) -> Hold {
        self.with(Needs::AWAKE)
    }

    /// No dimming the light, locking the screen or sleeping when idle, while the app is in
    /// front.
    pub fn light(self) -> Hold {
        self.with(Needs::LIGHT)
    }

    /// Wi-Fi power saving off.
    pub fn low_latency(self) -> Hold {
        self.with(Needs::LOW_LATENCY)
    }

    /// No sleeping, even for the power button, which locks the screen instead: for what the
    /// user wants to go on while nobody's looking, such as music playing. Only while it does.
    pub fn keep_running(self) -> Hold {
        self.with(Needs::KEEP_RUNNING)
    }

    /// Released after `limit` from now even if still alive: a backstop for holds that
    /// could leak. Said again, it counts from then.
    pub fn at_most(self, limit: Duration) -> Hold {
        client().tell(NAME, AT_MOST, &(self.handle.id(), Some(limit)));
        self
    }

    /// Released only when dropped, whatever limit it had: the one a [`Wake`] comes with,
    /// for a wake that has to last as long as it lasts.
    pub fn no_limit(self) -> Hold {
        client().tell(NAME, AT_MOST, &(self.handle.id(), None::<Duration>));
        self
    }
}

/// A named source of deadlines, lazy unless made to wake the system: a lazy one comes due
/// at the next wake.
pub struct Timer {
    name: String,
    wakes: bool,
    slack: Duration,
    limit: Option<Duration>,
}

impl Timer {
    pub fn new(name: impl Into<String>) -> Timer {
        Timer { name: name.into(), wakes: false, slack: Duration::ZERO, limit: Some(WAKE_LIMIT) }
    }

    /// Wake the system for this timer.
    pub fn wakes(mut self) -> Timer {
        self.wakes = true;
        self
    }

    /// May fire up to `slack` late, to share a wake-up with other timers.
    pub fn within(mut self, slack: Duration) -> Timer {
        self.slack = slack;
        self
    }

    /// A wake of this timer's is held for `limit` at most, rather than [`WAKE_LIMIT`]: for
    /// one whose work takes longer than that.
    pub fn at_most(mut self, limit: Duration) -> Timer {
        self.limit = Some(limit);
        self
    }

    /// A wake of this timer's is held until it's dropped, however long that is.
    pub fn no_limit(mut self) -> Timer {
        self.limit = None;
        self
    }

    /// Set from now, not from when this is first waited on.
    pub fn after(&self, delay: Duration) -> Sleep {
        let handle = client().handle();
        let pending = client().call(NAME, TIMER, &(handle.id(), self.name.as_str(), delay, self.wakes, self.slack, self.limit));
        Sleep { pending, handle: Some(handle) }
    }

    /// At `deadline`, in time since boot ([`crate::clock::since_boot`]), which counts the
    /// time asleep.
    pub fn at(&self, deadline: Duration) -> Sleep {
        self.after(deadline.saturating_sub(crate::clock::since_boot()))
    }

    /// Ticks every `period` from now. Periods missed while asleep are skipped: a lazy one
    /// ticks once on waking.
    pub fn every(self, period: Duration) -> Interval {
        let next = crate::clock::since_boot() + period;
        let pending = self.at(next);
        Interval { timer: self, period, next, pending }
    }
}

/// A deadline to wait for. Dropping it cancels it.
pub struct Sleep {
    // In this order: nothing's let go of until the call's been cancelled.
    pending: Pending<bool>,
    handle: Option<Handle>,
}

impl Future for Sleep {
    type Output = Wake;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context) -> Poll<Wake> {
        match Pin::new(&mut self.pending).poll(cx) {
            Poll::Ready(Ok(woke)) => {
                let handle = self.handle.take();
                Poll::Ready(Wake { hold: handle.filter(|_| woke) })
            }
            Poll::Ready(Err(e)) => panic!("a timer: {e}"),
            Poll::Pending => Poll::Pending,
        }
    }
}

/// A [`Timer`] ticking: see [`Timer::every`].
pub struct Interval {
    timer: Timer,
    period: Duration,
    next: Duration,
    /// The next tick, set before the last one was handed over: there's no moment with
    /// none set, in which a waking one's alarm would go unset for a sleep.
    pending: Sleep,
}

impl Interval {
    /// The next tick. Dropped before it comes, it's still set, for the next call.
    pub async fn tick(&mut self) -> Wake {
        let wake = (&mut self.pending).await;
        let now = crate::clock::since_boot();
        self.next += self.period;
        if self.next <= now {
            let missed = (now - self.next).as_nanos() / self.period.as_nanos() + 1;
            self.next += self.period * missed as u32;
        }
        self.pending = self.timer.at(self.next);
        wake
    }
}

/// A timer came due. If it woke the system, this holds the system up until it's dropped,
/// or for [`WAKE_LIMIT`], or for the limit its timer set with [`Timer::at_most`] or
/// [`Timer::no_limit`].
#[must_use = "the system may go back to sleep as soon as this is dropped"]
pub struct Wake {
    hold: Option<Handle>,
}

impl Wake {
    /// Whether this woke the system and holds it up.
    pub fn holds(&self) -> bool {
        self.hold.is_some()
    }

    /// The hold itself, to keep, to ask more of, or to give another limit or none.
    pub fn into_hold(self) -> Option<Hold> {
        self.hold.map(|handle| Hold { handle, needs: Needs::AWAKE })
    }
}
