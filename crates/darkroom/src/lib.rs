//! darkroom: a job-based media conversion engine.
//!
//! Original in, web-ready outputs and trustworthy metadata out. See the README.

pub mod api;
pub mod cli;
pub mod config;
pub mod error;
pub mod job;
pub mod keys;
pub mod metadata;
pub mod photo;
pub mod pipeline;
pub mod profile;
pub mod schema;
pub mod scratch;
pub mod sniff;
pub mod state;
pub mod storage;
pub mod tools;
pub mod video;
