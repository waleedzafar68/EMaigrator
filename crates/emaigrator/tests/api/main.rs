//! The HTTP API from outside. Run one module with `cargo nextest run -p emaigrator --test api base::`.

mod ai;
mod base;
mod batch;
#[path = "../common/mod.rs"]
mod common;
mod control;
mod data;
mod draft;
mod events;
mod finish_mail;
mod people;
mod report;
mod results;
mod second_pass;
mod support;
