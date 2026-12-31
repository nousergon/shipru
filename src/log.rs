//! Standard error carries JSON for programs and plain text for a person.

use std::{
    fmt,
    thread::{Scope, ScopedJoinHandle},
};

use tracing::{Event, Span, Subscriber, field::Field};
use tracing_subscriber::{
    fmt::{FmtContext, FormatEvent, FormatFields, MakeWriter, format, format::Writer},
    registry::LookupSpan,
};

pub static RUN: std::sync::LazyLock<uuid::Uuid> = std::sync::LazyLock::new(uuid::Uuid::new_v4);

pub const COMMAND_FAILED: &str = "command_failed";

struct Terminal;

impl<S, N> FormatEvent<S, N> for Terminal
where
    S: Subscriber + for<'a> LookupSpan<'a>,
    N: for<'a> FormatFields<'a> + 'static,
{
    fn format_event(&self, ctx: &FmtContext<'_, S, N>, mut writer: Writer<'_>, event: &Event<'_>) -> fmt::Result {
        if event.metadata().name() == COMMAND_FAILED {
            let mut error = None;
            event.record(&mut |field: &Field, value: &dyn fmt::Debug| {
                if field.name() == "error" {
                    error = Some(format!("{value:?}").replace(char::is_control, " "));
                }
            });
            if let Some(error) = error {
                return writeln!(writer, "shipru: {error}");
            }
        }
        format().compact().with_target(false).format_event(ctx, writer, event)
    }
}

pub fn terminal(writer: impl for<'a> MakeWriter<'a> + Send + Sync + 'static) -> impl Subscriber + Send + Sync {
    tracing_subscriber::fmt()
        .event_format(Terminal)
        .with_writer(writer)
        .finish()
}

pub fn json(writer: impl for<'a> MakeWriter<'a> + Send + Sync + 'static) -> impl Subscriber + Send + Sync {
    tracing_subscriber::fmt()
        .json()
        .flatten_event(true)
        .with_current_span(false)
        .with_writer(writer)
        .finish()
}

/// A thread whose lines belong to the same run. A plain one knows of none.
pub fn spawn<'scope, T: Send + 'scope>(
    scope: &'scope Scope<'scope, '_>,
    work: impl FnOnce() -> T + Send + 'scope,
) -> ScopedJoinHandle<'scope, T> {
    let run = Span::current();
    scope.spawn(move || run.in_scope(work))
}
