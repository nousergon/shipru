//! The rules of Shipru. Nothing here reads a file, the network or the clock.

mod event;
mod fault;
mod item;
pub mod spec;
mod verdict;

pub use event::{
    Action, Agent, Cancelled, Event, MergedBy, Role, Seconds, StopReason, Tokens, Trace, Unreviewed, Work,
};
pub use fault::{Draft, Fault, Issue, Ours};
pub use item::{Illegal, Item, ItemId, LINEAR, NotAnItemId, Review, Stage, TurnedDown};
pub use verdict::{Finding, Note, Verdict};
