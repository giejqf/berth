//! Berth domain model, workflow state machine, flow layout, and SQLite store.
//!
//! No GPUI and no processes here: the app drives the engine and executes the
//! [`engine::Effect`]s it returns.

pub mod activity;
pub mod ansi;
pub mod commands;
pub mod engine;
pub mod error;
pub mod files;
pub mod fleet;
pub mod flow;
pub mod ids;
pub mod links;
pub mod messages;
pub mod model;
pub mod paths;
pub mod policy;
pub mod prompt;
pub mod provider;
pub mod store;
pub mod transcript;
pub mod update;
pub mod usage;

pub use engine::{
    AnswerDelivery, AskAnswer, Decided, Effect, Engine, Posted, Recipient, Rewound, Sender,
    SlotAnswerPlan, Submission,
};
pub use error::{CoreError, Result};
pub use fleet::{FleetMember, FleetRole, FleetView, MemberStatus, Standing};
pub use model::*;
pub use policy::{AgentLimits, MessagePolicy};
pub use provider::{Provider, ProviderApi, ProviderKind, ProviderModel};
pub use store::{NewRawEvent, NewReviewComment, Store};
pub use usage::{ContextUsage, Quota};
