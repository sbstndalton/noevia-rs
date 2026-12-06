//! Noevia auth gateway for an upstream Hermes Agent API server (Hermes P1 prep, scaffold only).
//!
//! Spec: MS02 `~/noevia-work/agents/plans/2026-12-06-hermes-p1-auth-gateway.md`.
//!
//! Hermes has no user accounts: one bearer key per profile, and `X-Hermes-Session-Key` names a
//! conversation/memory scope that any key holder may set. This crate is the pure decision layer
//! that sits between an already-authenticated Noevia user and Hermes on loopback:
//!
//! * [`identity`] derives everything that names a user to Hermes (the Hermes profile, the MCP
//!   user scope, `X-Hermes-Session-Key`, the profile's upstream bearer key) on the server only,
//!   from the authenticated Noevia account id and server secrets;
//! * [`headers`] refuses client-supplied identity headers and forwards only an allowlist;
//! * [`routes`] is the route allowlist that keeps Hermes's API shape for the phone apps;
//! * [`api_keys`] is the per-user `nvh_` app key format, hashing, rotation and revocation;
//! * [`egress`] is the per-turn Web-chip decision (no internet unless the turn allows it);
//! * [`gateway`] chains them: switch, route, auth, headers, ownership, rewrite to `/p/<profile>/`.
//!
//! Nothing here does I/O, opens a socket or reads a database. The switch
//! ([`config::SWITCH_ENV`]) defaults OFF, and no binary in the workspace depends on this crate.

pub mod api_keys;
pub mod config;
pub mod egress;
pub mod gateway;
pub mod headers;
pub mod identity;
pub mod routes;

mod hex;

pub use config::{GatewayConfig, Switch};
pub use gateway::{
    AccountPolicy, Gateway, InboundRequest, OwnershipCheck, OwnershipLedger, Prepared, Refusal,
    UpstreamRequest,
};
pub use identity::{
    AccountId, AuthVia, AuthenticatedUser, ProfileName, Role, ScopeSecret, SessionKey, UserScope,
};
pub use routes::Route;
