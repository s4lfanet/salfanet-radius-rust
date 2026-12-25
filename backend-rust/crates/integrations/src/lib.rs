//! Clients for the systems around the backend. Nothing here knows about the
//! database or business rules.

pub mod fcm;
pub mod mikrotik;
pub mod payment_gateway;
pub mod radclient;
pub mod systemd;
pub mod whatsapp;
