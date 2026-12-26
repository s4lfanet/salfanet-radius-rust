//! Read models. Field names, nullability and ordering reproduce what the
//! legacy Prisma queries return, because web and Flutter clients depend on it.

pub mod activity;
pub mod analytics;
pub mod areas;
pub mod audit;
pub mod banners;
mod calendar;
pub mod catalog;
pub mod company;
pub mod customers;
pub mod dashboard;
pub mod installers;
pub mod invoices;
pub mod json;
pub mod monitoring;
pub mod online;
pub mod outbox;
pub mod overview;
pub mod people;
pub mod period;
pub mod qris;
pub mod qris_code;
pub mod qris_text;
pub mod rbac;
pub mod requests;
pub mod role_templates;
pub mod routers;
