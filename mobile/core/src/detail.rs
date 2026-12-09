//! Item details fetched on demand ([`crate::HalClient::request_detail`]):
//! a tool's whole output (or input, or a subagent's steps) when the item
//! came cut short. The remote client loads and caps them
//! ([`hal_remote_client::DetailUpdate`]); these are its updates as the
//! apps' records.

use hal_remote_client as client;
use hal_remote_proto as proto;

use crate::views::to_i64;

/// Which part of an item a detail is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, uniffi::Enum)]
pub enum DetailPart {
    /// A tool's whole input, as JSON.
    ToolInput,
    /// A tool's whole output.
    ToolOutput,
    /// A subagent's steps, as a JSON list.
    SubSteps,
}

impl From<DetailPart> for proto::DetailPart {
    fn from(part: DetailPart) -> Self {
        match part {
            DetailPart::ToolInput => proto::DetailPart::ToolInput,
            DetailPart::ToolOutput => proto::DetailPart::ToolOutput,
            DetailPart::SubSteps => proto::DetailPart::SubSteps,
        }
    }
}

impl DetailPart {
    fn from_proto(part: proto::DetailPart) -> Option<Self> {
        match part {
            proto::DetailPart::ToolInput => Some(DetailPart::ToolInput),
            proto::DetailPart::ToolOutput => Some(DetailPart::ToolOutput),
            proto::DetailPart::SubSteps => Some(DetailPart::SubSteps),
            proto::DetailPart::Unknown => None,
        }
    }
}

/// Where a detail stands.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum DetailState {
    Loading,
    /// Show `reason` and offer to ask again.
    Failed {
        reason: String,
    },
    /// All of it. `truncated`: the Mac serves only so much (8 MB), and
    /// this is where it stopped: say the rest is on the computer.
    Ready {
        text: String,
        truncated: bool,
    },
    /// The item changed, the connection was made again, or the core let
    /// the text go to save memory: drop what's shown of it. Asking again
    /// fetches it as the item is now.
    Outdated,
}

/// A detail's new state ([`crate::Changes::details`]). Keep at most the
/// latest per thread, item and part, and only while it's shown.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Record)]
pub struct DetailUpdate {
    pub thread: String,
    /// The item's id ([`crate::ItemView::id`]).
    pub item: i64,
    pub part: DetailPart,
    /// The item's revision it's for (on this connection).
    pub rev: i64,
    pub state: DetailState,
}

impl DetailUpdate {
    /// `None` for a part this core doesn't know.
    pub(crate) fn from_client(update: client::DetailUpdate) -> Option<Self> {
        let state = match update.state {
            client::DetailState::Loading => DetailState::Loading,
            client::DetailState::Failed(reason) => DetailState::Failed { reason },
            client::DetailState::Ready { text, truncated } => {
                DetailState::Ready { text, truncated }
            }
            client::DetailState::Outdated => DetailState::Outdated,
        };
        Some(DetailUpdate {
            part: DetailPart::from_proto(update.key.part)?,
            thread: update.key.thread,
            item: to_i64(update.key.item),
            rev: to_i64(update.rev),
            state,
        })
    }
}
