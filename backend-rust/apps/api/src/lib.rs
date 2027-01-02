//! HTTP surface: migrated `/api` reads, and operational endpoints that nginx
//! does not route and that refuse callers from other machines.

mod activity;
mod admin;
mod admin_radius_sync;
mod apk;
mod areas;
mod auto_isolir;
mod auto_renewal;
mod auto_stop;
mod billing_messages;
mod body;
pub mod cache;
mod check_isolation;
mod cleanup;
mod coa;
mod collector;
mod collector_dashboard;
mod collector_ont;
mod collector_pay;
mod collector_promise;
mod collector_send;
mod collector_setoran;
mod collector_users;
mod company_settings;
mod cron;
mod customer_auth;
mod customer_dashboard;
mod customer_files;
mod customer_notices;
mod customer_payments;
mod customer_reads;
mod customer_requests;
mod customer_transfers;
mod email_settings;
mod error;
mod external_tasks;
mod first_period;
mod freeradius;
mod freeradius_backup;
mod freeradius_data;
mod freeradius_files;
mod gateway;
mod gateway_admin;
mod gateway_callback;
mod hotspot_profiles;
mod hotspot_status;
mod hotspot_sync;
mod hotspot_vouchers;
mod installer_manage;
mod installers;
mod internal;
mod invoice_generate;
mod invoice_jobs;
mod invoice_reminder;
mod invoices_write;
mod isolation_settings;
mod js_date;
pub mod live;
mod login;
mod manual_payments;
mod map_settings;
mod middleware;
mod payment_create;
mod payment_lookup;
mod payment_webhook;
mod payments_ledger;
mod portal;
mod pppoe_activity;
mod pppoe_addons;
mod pppoe_approvals;
mod pppoe_bulk_sync;
mod pppoe_bulk_update;
mod pppoe_create;
mod pppoe_customers;
mod pppoe_deposit;
mod pppoe_local_secrets;
mod pppoe_monitor;
mod pppoe_profiles;
mod pppoe_session_sync;
mod pppoe_status;
mod pppoe_sync;
mod pppoe_update;
mod public;
mod public_pay;
mod push;
mod push_token;
mod qr_image;
mod qris_manual;
mod qris_notify;
mod qris_settings;
mod qris_status;
mod query;
mod radius;
pub mod rate_limit;
mod repair_auto_stop;
mod router_access;
mod routers_write;
mod scheduler;
mod sessions_disconnect;
mod sessions_export;
mod sessions_list;
mod sessions_realtime;
mod sessions_sync;
mod speed;
pub use scheduler::start as start_scheduler;
mod system;
mod system_radius;
mod totp;
mod users_export;
mod voucher_print;
mod webhook_balance;
mod webhook_voucher;
mod whatsapp;
mod whatsapp_broadcast;
mod whatsapp_broadcast_invoice;
mod whatsapp_device;
mod whatsapp_send;
mod whatsapp_settings;
mod whatsapp_webhook;

use std::{sync::Arc, time::Duration};

use axum::{
    Router,
    extract::DefaultBodyLimit,
    http::{HeaderName, HeaderValue, StatusCode, header},
    routing::{get, post},
};
use chrono_tz::Tz;
use metrics_exporter_prometheus::PrometheusHandle;
use salfanet_auth::Authenticator;
use sqlx::MySqlPool;
use tower::ServiceBuilder;
use tower_http::{
    catch_panic::CatchPanicLayer,
    limit::RequestBodyLimitLayer,
    request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer},
    set_header::SetResponseHeaderLayer,
    timeout::TimeoutLayer,
    trace::TraceLayer,
};

const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
pub use pppoe_monitor::event_token;

/// Upload routes are added outside this limit with their own.
const BODY_LIMIT: usize = 1024 * 1024;
/// A receipt photo: the route refuses over 5 MB itself; nginx stops at this size too.
const UPLOAD_LIMIT: usize = 20 * 1024 * 1024;

pub struct AppState {
    pub pool: MySqlPool,
    pub auth: Authenticator,
    pub metrics: PrometheusHandle,
    /// `RADIUS_SERVER_IP` or `VPS_IP`; detected from the interfaces if unset.
    pub radius_server_ip: Option<String>,
    pub fallback_timezone: Tz,
    pub limiter: rate_limit::RateLimiter,
    /// Deletes the legacy Redis cache keys that Rust writes make stale (ADR 020).
    pub cache: cache::Invalidator,
    /// What each router last said about its PPP sessions.
    pub live: live::Sessions,
    /// `None` unless `RUST_PUSH_ENABLED=true`: no push is sent then.
    pub push: Option<Arc<salfanet_integrations::fcm::Client>>,
    /// `RUST_ROUTER_ACCESS_ENABLED=true`: PPP secrets, hotspot users and sessions may be changed. Off otherwise.
    pub router_access: bool,
    /// Proves that a PPPoE event comes from a router this system set up; goes into the router scripts.
    pub pppoe_event_token: String,
    /// `RUST_CRON_ENABLED=true`: scheduled jobs run here.
    pub cron_enabled: bool,
    pub cron_secret: Option<secrecy::SecretString>,
    /// `None` unless `RUST_WHATSAPP_ENABLED=true`: nothing is sent then.
    pub whatsapp: Option<salfanet_integrations::whatsapp::Client>,
    /// `UPLOAD_DIR`: where uploaded files are kept and nginx serves `/uploads/` from.
    pub upload_dir: std::path::PathBuf,
    /// Where payment links are asked for.
    pub gateways: salfanet_integrations::payment_gateway::Gateways,
}

/// Headers `backend/next.config.ts` puts on every `/api` response.
const API_HEADERS: [(HeaderName, &str); 5] = [
    (header::ACCESS_CONTROL_ALLOW_ORIGIN, "*"),
    (
        header::ACCESS_CONTROL_ALLOW_METHODS,
        "GET,POST,PUT,DELETE,PATCH,OPTIONS",
    ),
    (
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        "Content-Type, Authorization, x-cron-secret, x-requested-with",
    ),
    (header::ACCESS_CONTROL_ALLOW_CREDENTIALS, "true"),
    (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
];

/// Only reads are registered here; nginx keeps every other method on Node.
fn api_routes() -> Router<Arc<AppState>> {
    let mut routes = Router::new()
        .route(
            "/api/pppoe/customers",
            get(pppoe_customers::list)
                .post(pppoe_customers::create)
                .put(pppoe_customers::update)
                .delete(pppoe_customers::delete),
        )
        .route(
            "/api/pppoe/areas",
            get(admin::areas)
                .post(areas::create)
                .put(areas::update)
                .delete(areas::delete),
        )
        .route(
            "/api/pppoe/profiles",
            get(admin::pppoe_profiles)
                .post(pppoe_profiles::create)
                .put(pppoe_profiles::update)
                .delete(pppoe_profiles::remove),
        )
        .route(
            "/api/pppoe/profiles/sync-radius",
            axum::routing::post(pppoe_profiles::sync_radius),
        )
        .route("/api/radius/coa", get(coa::info).post(coa::act))
        .route(
            "/api/system/radius",
            get(system_radius::show).post(system_radius::restart),
        )
        .route(
            "/api/admin/system/freeradius-backup",
            get(freeradius_backup::show).post(freeradius_backup::make),
        )
        .route(
            "/api/admin/system/freeradius-backup/download",
            get(freeradius_backup::download),
        )
        .route(
            "/api/admin/system/freeradius-backup/restore",
            axum::routing::post(freeradius_backup::put_back),
        )
        .route("/api/freeradius/status", get(freeradius::status))
        .route("/api/freeradius/config/list", get(freeradius_files::list))
        .route(
            "/api/freeradius/config/read",
            axum::routing::post(freeradius_files::read),
        )
        .route(
            "/api/freeradius/config/save",
            axum::routing::post(freeradius_files::save),
        )
        .route("/api/freeradius/logs", get(freeradius_files::logs))
        .route(
            "/api/freeradius/radtest",
            axum::routing::post(freeradius_data::radtest),
        )
        .route(
            "/api/freeradius/radcheck",
            get(freeradius_data::radcheck_list)
                .post(freeradius_data::radcheck_create)
                .delete(freeradius_data::radcheck_delete),
        )
        .route("/api/freeradius/auth-log", get(freeradius_data::auth_log))
        .route(
            "/api/freeradius/start",
            axum::routing::post(freeradius::start),
        )
        .route(
            "/api/freeradius/stop",
            axum::routing::post(freeradius::stop),
        )
        .route(
            "/api/freeradius/restart",
            axum::routing::post(freeradius::restart),
        )
        .route(
            "/api/freeradius/cleanup-stale",
            axum::routing::post(freeradius::cleanup_stale),
        )
        .route(
            "/api/network/routers",
            get(admin::routers)
                .post(routers_write::create)
                .put(routers_write::update)
                .delete(routers_write::remove),
        )
        .route(
            "/api/pppoe/installers",
            get(admin::installers).post(installers::create),
        )
        .route(
            "/api/invoices",
            get(admin::invoices)
                .post(invoices_write::create)
                .put(invoices_write::update)
                .delete(invoices_write::remove),
        )
        .route("/api/invoices/check", get(invoices_write::check))
        .route(
            "/api/pppoe/users",
            get(admin::customers)
                .post(pppoe_create::create)
                .put(pppoe_update::collection)
                .delete(pppoe_create::remove),
        )
        .route(
            "/api/pppoe/approvals",
            get(pppoe_approvals::list).post(pppoe_approvals::decide),
        )
        .route(
            "/api/pppoe/users/online-status",
            get(activity::online_status),
        )
        .route(
            "/api/notifications",
            get(activity::notifications)
                .put(activity::mark_notifications_read)
                .delete(activity::delete_notifications),
        )
        .route(
            "/api/manual-payments",
            get(activity::manual_payments).post(manual_payments::submit),
        )
        .route(
            "/api/manual-payments/{id}",
            get(manual_payments::one)
                .patch(manual_payments::decide)
                .delete(manual_payments::remove),
        )
        .route("/api/admin/registrations", get(activity::registrations))
        .route(
            "/api/admin/users/{id}/permissions",
            get(activity::user_permissions),
        )
        .route("/api/invoices/counts", get(activity::invoice_counts))
        .route(
            "/api/dashboard/payment-activity",
            get(activity::payment_activity),
        )
        .route("/api/dashboard/stats", get(activity::dashboard_stats))
        .route(
            "/api/dashboard/analytics",
            get(activity::dashboard_analytics),
        )
        .route("/api/dashboard/new-customers", get(activity::new_customers))
        .route("/api/dashboard/revenue-trend", get(activity::revenue_trend))
        // Static siblings that are not ported yet stay on Node, so
        // the proxy must not forward them here.
        .route(
            "/api/pppoe/users/status",
            axum::routing::put(pppoe_status::change),
        )
        .route(
            "/api/pppoe/installers/import-technicians",
            get(installer_manage::waiting).post(installer_manage::import),
        )
        .route(
            "/api/pppoe/installers/{id}",
            axum::routing::patch(installer_manage::change),
        )
        .route("/api/pppoe/customers/export", get(customer_files::export))
        .route(
            "/api/pppoe/customers/bulk",
            get(customer_files::template).post(customer_files::import),
        )
        .route(
            "/api/admin/pppoe/users/{id}/deposit",
            get(pppoe_deposit::history).post(pppoe_deposit::top_up),
        )
        .route(
            "/api/admin/pppoe/repair-auto-stop",
            get(repair_auto_stop::list).post(repair_auto_stop::repair),
        )
        .route(
            "/api/network/routers/{id}/pppoe-monitor",
            get(pppoe_monitor::show)
                .post(pppoe_monitor::install)
                .delete(pppoe_monitor::remove),
        )
        .route(
            "/api/admin/pppoe/radius-sync",
            get(admin_radius_sync::report).post(admin_radius_sync::retry),
        )
        .route(
            "/api/admin/pppoe/sync-all-radius",
            post(admin_radius_sync::sync_all),
        )
        .route(
            "/api/pppoe/users/sync-check",
            get(pppoe_local_secrets::check).post(pppoe_local_secrets::fix),
        )
        .route(
            "/api/pppoe/users/migrate-local-auth",
            post(pppoe_local_secrets::migrate),
        )
        .route(
            "/api/pppoe/users/bulk-migrate-radius",
            post(pppoe_bulk_sync::bulk_migrate_radius),
        )
        .route(
            "/api/pppoe/users/bulk-sync-radius",
            post(pppoe_bulk_sync::bulk_sync_radius),
        )
        .route("/api/pppoe/users/export", get(users_export::export))
        .route(
            "/api/pppoe/users/bulk-update",
            axum::routing::put(pppoe_bulk_update::update),
        )
        .route(
            "/api/pppoe/users/check-isolation",
            get(check_isolation::check),
        )
        .route(
            "/api/pppoe/users/{id}/addons",
            get(pppoe_addons::list).post(pppoe_addons::add),
        )
        .route(
            "/api/customer-addons/{id}",
            axum::routing::delete(pppoe_addons::stop),
        )
        .route(
            "/api/pppoe/users/{id}/activity",
            get(pppoe_activity::activity),
        )
        .route(
            "/api/pppoe/users/bulk-status",
            axum::routing::put(pppoe_status::bulk),
        )
        .route(
            "/api/pppoe/users/{id}",
            get(admin::customer).put(pppoe_update::one),
        )
        .route(
            "/api/pppoe/users/{id}/mark-paid",
            post(customer_payments::mark_paid),
        )
        .route(
            "/api/pppoe/users/{id}/extend",
            post(customer_payments::extend),
        )
        .route(
            "/api/pppoe/users/{id}/promise",
            get(customer_payments::promises)
                .post(customer_payments::promise)
                .delete(customer_payments::cancel_promise),
        )
        .route(
            "/api/pppoe/users/{id}/sync-radius",
            axum::routing::post(pppoe_sync::sync_radius),
        )
        .route(
            "/api/pppoe/users/filter-options",
            get(admin::customer_filter_options),
        )
        .route(
            "/api/admin/ont-removal-tasks/assignees",
            get(admin::ont_removal_assignees),
        )
        .route(
            "/api/collector/setoran/collectors",
            get(admin::setoran_collectors),
        )
        .route("/api/collector/setoran", get(collector_setoran::setoran))
        .route(
            "/api/collector/setoran/unassigned",
            get(collector_setoran::unassigned).post(collector_setoran::assign),
        )
        .route(
            "/api/collector/setoran/confirm",
            axum::routing::post(collector_setoran::confirm_invoices),
        )
        .route(
            "/api/collector/confirm-settlement",
            axum::routing::post(collector_setoran::confirm_day)
                .delete(collector_setoran::unconfirm_day),
        )
        .route("/api/network/incidents", get(admin::network_incidents))
        .route("/api/backup/history", get(admin::backup_history))
        .route("/api/permissions", get(admin::permissions))
        .route(
            "/api/permissions/role/{role}",
            get(public::role_permissions),
        )
        .route("/api/evoucher/profiles", get(public::evoucher_profiles))
        .route("/api/public/stats", get(public::stats))
        .route("/api/admin/system/info", get(system::info))
        .route(
            "/api/admin/system/changelog",
            get(system::changelog).post(system::update),
        )
        .route("/api/admin/payment-proofs", get(admin::payment_proofs))
        .route("/api/admin/suspend-requests", get(admin::suspend_requests))
        .route("/api/admin/auth/verify", axum::routing::post(login::verify))
        .route(
            "/api/admin/auth/verify-2fa",
            axum::routing::post(login::verify_2fa),
        )
        .route(
            "/api/admin/auth/pre-login",
            axum::routing::post(login::pre_login),
        )
        .route(
            "/api/collector/auth/login",
            axum::routing::post(portal::collector_login),
        )
        .route(
            "/api/collector/auth/logout",
            axum::routing::post(portal::collector_logout),
        )
        .route(
            "/api/collector/auth/session",
            get(portal::collector_session),
        )
        .route("/api/sessions", get(sessions_list::list))
        .route("/api/sessions/sync", post(sessions_sync::sync))
        .route("/api/sessions/export", get(sessions_export::export))
        .route("/api/sessions/realtime", get(sessions_realtime::realtime))
        .route(
            "/api/sessions/disconnect",
            post(sessions_disconnect::disconnect),
        )
        .route("/api/collector/list", get(collector::list))
        .route(
            "/api/collector/ont-removals",
            get(collector_ont::list).post(collector_ont::create),
        )
        .route(
            "/api/collector/ont-removals/{id}",
            axum::routing::patch(collector_ont::update),
        )
        .route(
            "/api/collector/dashboard",
            get(collector_dashboard::dashboard),
        )
        .route(
            "/api/collector/send-invoice",
            axum::routing::post(collector_send::send_invoice),
        )
        .route(
            "/api/customer/login",
            axum::routing::post(customer_auth::mobile_login),
        )
        .route(
            "/api/customer/auth/login",
            axum::routing::post(customer_auth::login),
        )
        .route(
            "/api/customer/auth/bypass-login",
            axum::routing::post(customer_auth::bypass_login),
        )
        .route(
            "/api/customer/auth/send-otp",
            axum::routing::post(customer_auth::send_otp),
        )
        .route(
            "/api/customer/auth/verify-otp",
            axum::routing::post(customer_auth::verify_otp),
        )
        .route(
            "/api/customer/auth/logout",
            axum::routing::post(customer_auth::logout),
        )
        .route("/api/customer/me", get(customer_auth::me))
        .route(
            "/api/customer/tickets",
            get(customer_requests::tickets).post(customer_requests::create_ticket),
        )
        .route(
            "/api/customer/suspend-request",
            get(customer_requests::suspension)
                .post(customer_requests::request_suspension)
                .delete(customer_requests::cancel_suspension),
        )
        .route(
            "/api/customer/notifications",
            get(customer_notices::list).patch(customer_notices::mark_read),
        )
        .route(
            "/api/customer/dashboard",
            get(customer_dashboard::dashboard),
        )
        .route(
            "/api/customer/profile",
            get(customer_reads::profile).patch(customer_reads::update_profile),
        )
        .route("/api/customer/packages", get(customer_reads::packages))
        .route("/api/customer/invoices", get(customer_reads::invoices))
        .route(
            "/api/customer/payment-history",
            get(customer_reads::payment_history),
        )
        .route("/api/customer/usage", get(customer_reads::usage))
        .route(
            "/api/customer/payment-methods",
            get(customer_transfers::payment_methods),
        )
        .route(
            "/api/customer/payments",
            get(customer_transfers::list).post(customer_transfers::claim),
        )
        .route(
            "/api/customer/app-notices",
            get(customer_reads::app_notices),
        )
        .route(
            "/api/customer/referral/rewards",
            get(customer_reads::referral_rewards),
        )
        .route(
            "/api/customer/auto-renewal",
            axum::routing::post(customer_reads::auto_renewal),
        )
        .route(
            "/api/customer/notifications/{id}/read",
            axum::routing::post(customer_reads::read_notification),
        )
        .route(
            "/api/admin/push-token",
            axum::routing::post(push_token::admin).delete(push_token::remove_admin),
        )
        .route(
            "/api/agent/push-token",
            axum::routing::post(push_token::agent).delete(push_token::remove_agent),
        )
        .route(
            "/api/collector/push-token",
            axum::routing::post(push_token::collector).delete(push_token::remove_collector),
        )
        .route(
            "/api/customer/push-token",
            axum::routing::post(push_token::customer).delete(push_token::remove_customer),
        )
        .route(
            "/api/technician/push-token",
            axum::routing::post(push_token::technician).delete(push_token::remove_technician),
        )
        .route(
            "/api/collector/promise",
            axum::routing::post(collector_promise::create),
        )
        .route(
            "/api/collector/mark-paid",
            axum::routing::post(collector_pay::mark_paid),
        )
        .route("/api/collector/users", get(collector_users::users))
        .route("/api/collector/isolir", get(collector_users::isolir))
        .route("/api/collector/proofs", get(collector_users::proofs))
        .route("/api/collector/history", get(collector::history))
        .route(
            "/api/collector/my-settlements",
            get(collector::my_settlements),
        )
        .route(
            "/api/collector/notifications",
            get(collector::notifications)
                .post(collector::mark_notifications)
                .delete(collector::delete_notifications),
        )
        .route(
            "/api/collector/my-collections",
            get(collector::my_collections),
        )
        .route(
            "/api/technician/auth/login",
            axum::routing::post(portal::technician_login),
        )
        .route(
            "/api/technician/auth/logout",
            axum::routing::post(portal::technician_logout),
        )
        .route(
            "/api/technician/auth/session",
            get(portal::technician_session),
        )
        .route("/api/public/apk-releases", get(apk::apk_releases))
        .route("/api/health", get(public::health))
        // Opened from a payment link, without signing in.
        .route("/api/pay/manual", get(public_pay::manual))
        .route("/api/pay/{token}", get(public_pay::by_token))
        .route(
            "/api/payment-gateway/config",
            get(gateway_admin::configs).post(gateway_admin::save),
        )
        .route(
            "/api/payment-gateway/webhook-logs",
            get(gateway_admin::webhook_logs),
        )
        .route(
            "/api/payment-gateway/qris-mandiri",
            get(qris_settings::config).post(qris_settings::save),
        )
        .route(
            "/api/payment-gateway/qris-mandiri/unmatched",
            get(gateway::qris_unmatched),
        )
        .route(
            "/api/payment-gateway/qris-mandiri/unmatched/{id}",
            post(qris_manual::handle_unmatched),
        )
        .route("/api/payment/qris-test", post(qris_manual::simulate))
        .route("/api/payment/qris-status", get(qris_status::status))
        .route(
            "/api/payment/qris-notify",
            get(qris_notify::hello).post(qris_notify::receive),
        )
        .route(
            "/api/company",
            get(company_settings::read).post(company_settings::save),
        )
        .route("/api/company/info", get(public::company_info))
        .route("/api/settings/company", get(public::settings_company))
        .route(
            "/api/settings/isolation",
            get(isolation_settings::read).put(isolation_settings::save),
        )
        .route(
            "/api/settings/isolation/templates",
            get(isolation_settings::templates).post(isolation_settings::create_template),
        )
        .route(
            "/api/settings/isolation/templates/{id}",
            get(isolation_settings::read_template)
                .put(isolation_settings::update_template)
                .delete(isolation_settings::delete_template),
        )
        .route(
            "/api/settings/isolation/postpaid-mode",
            get(isolation_settings::modes).post(isolation_settings::apply_mode),
        )
        .route(
            "/api/settings/email",
            get(email_settings::read).post(email_settings::save),
        )
        .route(
            "/api/settings/email/templates",
            get(email_settings::templates).post(email_settings::create_template),
        )
        .route(
            "/api/settings/email/templates/{id}",
            axum::routing::put(email_settings::update_template)
                .delete(email_settings::delete_template),
        )
        .route("/api/email/history", get(email_settings::history))
        .route(
            "/api/whatsapp/providers",
            get(whatsapp_settings::providers).post(whatsapp_settings::create_provider),
        )
        .route(
            "/api/whatsapp/providers/{id}",
            axum::routing::put(whatsapp_settings::update_provider)
                .delete(whatsapp_settings::delete_provider),
        )
        .route(
            "/api/whatsapp/templates",
            get(whatsapp_settings::templates).post(whatsapp_settings::create_template),
        )
        .route(
            "/api/whatsapp/templates/{id}",
            axum::routing::put(whatsapp_settings::update_template)
                .delete(whatsapp_settings::delete_template),
        )
        .route(
            "/api/whatsapp/reminder-settings",
            get(whatsapp_settings::read_reminder).put(whatsapp_settings::save_reminder),
        )
        .route("/api/whatsapp/send", post(whatsapp_send::send))
        .route(
            "/api/whatsapp/broadcast",
            post(whatsapp_broadcast::broadcast),
        )
        .route(
            "/api/whatsapp/broadcast-invoice",
            post(whatsapp_broadcast_invoice::broadcast_invoice),
        )
        .route("/api/whatsapp/providers/{id}/qr", get(whatsapp_device::qr))
        .route(
            "/api/whatsapp/providers/{id}/restart",
            post(whatsapp_device::restart),
        )
        .route(
            "/api/whatsapp/providers/{id}/test",
            post(whatsapp_send::test),
        )
        .route(
            "/api/whatsapp/providers/{id}/status",
            get(whatsapp_send::status),
        )
        .route(
            "/api/whatsapp/webhook",
            get(whatsapp_webhook::verify).post(whatsapp_webhook::receive),
        )
        .route("/api/whatsapp/history", get(whatsapp_settings::history))
        .route(
            "/api/settings/map",
            get(map_settings::read).put(map_settings::save),
        )
        .route(
            "/api/permissions/role-templates",
            get(admin::role_templates),
        )
        .route("/api/public/areas", get(public::areas))
        .route("/api/public/profiles", get(public::public_profiles))
        .route(
            "/api/public/payment-gateways",
            get(public::public_payment_gateways),
        )
        .route("/api/public/promo-banners", get(public::promo_banners))
        .route("/api/public/company", get(public::public_company));
    // FreeRADIUS's own hooks: this machine only, as in the legacy backend.
    let hooks = Router::new()
        .route(
            "/api/radius/authorize",
            axum::routing::post(radius::authorize),
        )
        .route(
            "/api/radius/post-auth",
            axum::routing::post(radius::post_auth),
        )
        .route(
            "/api/radius/accounting",
            axum::routing::post(radius::accounting),
        )
        .route_layer(axum::middleware::from_fn(middleware::local_only));
    routes = routes.merge(hooks);
    // A scheduled job takes as long as its customers need, so it is added after the request limit.
    routes = routes
        .route_layer(request_limit())
        .route("/api/cron", axum::routing::post(cron::run))
        // These wait for every router, and a batch can be large.
        .merge(hotspot_routes())
        // One bill per customer, or a message gateway that is slow to answer.
        // The gateway may take its own 20 seconds; cut short, the link it made would not be recorded.
        .route(
            "/api/payment/create",
            get(payment_create::not_allowed).post(payment_create::create),
        )
        .route("/api/payment/check-order", get(payment_lookup::check_order))
        .route(
            "/api/payment/duitku-methods",
            get(payment_lookup::duitku_methods),
        )
        // A gateway's callback settles a bill and reopens a customer; cut short, the rest would be lost.
        .route(
            "/api/payment/webhook",
            get(payment_webhook::back).post(payment_webhook::receive),
        )
        .route("/api/invoices/generate", post(invoices_write::generate))
        .route(
            "/api/invoices/send-reminder",
            post(invoices_write::send_reminder),
        );
    with_api_headers(routes)
}

fn with_api_headers(mut routes: Router<Arc<AppState>>) -> Router<Arc<AppState>> {
    for (name, value) in API_HEADERS {
        routes = routes.route_layer(SetResponseHeaderLayer::overriding(
            name,
            HeaderValue::from_static(value),
        ));
    }
    routes
}

/// Routes that take files, so the general body limit does not apply to them.
fn upload_routes() -> Router<Arc<AppState>> {
    with_api_headers(
        Router::new()
            .route("/api/upload/payment-proof", post(public_pay::upload))
            .route(
                "/api/admin/system/freeradius-backup/upload",
                post(freeradius_backup::upload),
            )
            .route(
                "/api/customer/payments/{id}/proof",
                post(customer_transfers::proof),
            )
            .route_layer(DefaultBodyLimit::disable())
            .route_layer(RequestBodyLimitLayer::new(UPLOAD_LIMIT))
            .route_layer(request_limit()),
    )
}

fn hotspot_routes() -> Router<Arc<AppState>> {
    Router::new()
        .route(
            "/api/hotspot/profiles",
            get(admin::hotspot_profiles)
                .post(hotspot_profiles::create)
                .put(hotspot_profiles::update)
                .delete(hotspot_profiles::remove),
        )
        .route("/api/hotspot/profiles/sync", post(hotspot_profiles::sync))
        .route(
            "/api/hotspot/voucher",
            get(hotspot_vouchers::list)
                .post(hotspot_vouchers::generate)
                .patch(hotspot_vouchers::patch)
                .delete(hotspot_vouchers::remove),
        )
        .route(
            "/api/hotspot/voucher/{id}",
            axum::routing::delete(hotspot_vouchers::remove_one)
                .post(hotspot_vouchers::send_whatsapp_by_id),
        )
        .route(
            "/api/hotspot/voucher/bulk",
            get(hotspot_vouchers::csv).post(hotspot_vouchers::import),
        )
        .route(
            "/api/hotspot/voucher/bulk-delete",
            post(hotspot_vouchers::bulk_delete),
        )
        .route(
            "/api/hotspot/voucher/delete-expired",
            post(hotspot_vouchers::delete_expired),
        )
        .route(
            "/api/hotspot/voucher/delete-multiple",
            post(hotspot_vouchers::delete_multiple),
        )
        .route(
            "/api/hotspot/voucher/manual",
            post(hotspot_vouchers::manual),
        )
        .route(
            "/api/hotspot/voucher/resync",
            post(hotspot_vouchers::resync),
        )
        .route(
            "/api/hotspot/voucher/sync-status",
            post(hotspot_status::sync),
        )
        .route(
            "/api/hotspot/voucher/cleanup-mikrotik",
            post(hotspot_status::clean_up),
        )
        .route(
            "/api/hotspot/voucher/print-html",
            post(voucher_print::print),
        )
        .route(
            "/api/voucher-templates",
            get(voucher_print::list).post(voucher_print::create),
        )
        .route(
            "/api/voucher-templates/presets",
            get(voucher_print::preset_list).post(voucher_print::preset_install),
        )
        .route(
            "/api/voucher-templates/{id}",
            get(voucher_print::one)
                .put(voucher_print::update)
                .delete(voucher_print::remove),
        )
        .route(
            "/api/hotspot/voucher/send-whatsapp",
            post(hotspot_vouchers::send_whatsapp),
        )
}

fn request_limit() -> TimeoutLayer {
    TimeoutLayer::with_status_code(StatusCode::REQUEST_TIMEOUT, REQUEST_TIMEOUT)
}

pub fn router(state: Arc<AppState>) -> Router {
    system::mark_started();
    public::mark_started();
    let internal = Router::new()
        .route("/health", get(internal::health))
        .route("/ready", get(internal::ready))
        .route("/metrics", get(internal::metrics))
        .route("/openapi.json", get(internal::openapi))
        .route("/internal/auth/admin", get(internal::admin))
        .route("/internal/auth/technician", get(internal::technician))
        .route("/internal/auth/collector", get(internal::collector))
        .route("/internal/auth/agent", get(internal::agent))
        .route("/internal/auth/customer", get(internal::customer))
        .route_layer(axum::middleware::from_fn(middleware::local_only))
        .route_layer(request_limit());

    internal
        .merge(api_routes())
        .layer(RequestBodyLimitLayer::new(BODY_LIMIT))
        .merge(upload_routes())
        .route_layer(axum::middleware::from_fn(middleware::record_metrics))
        .layer(
            ServiceBuilder::new()
                .layer(SetRequestIdLayer::x_request_id(MakeRequestUuid))
                // Path only: query strings and headers can carry tokens.
                .layer(TraceLayer::new_for_http().make_span_with(middleware::request_span))
                .layer(PropagateRequestIdLayer::x_request_id())
                .layer(CatchPanicLayer::new()),
        )
        .with_state(state)
}
