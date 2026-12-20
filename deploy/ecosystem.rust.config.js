/**
 * PM2 definition of the optional Rust backend (docs/rust-migration/26).
 *
 * Dipakai oleh deploy/install-frontend-rust.sh dan deploy/rust-update.sh (APP_DIR = folder clone repo ini):
 *
 *   APP_DIR=/opt/salfanet-rust pm2 start deploy/ecosystem.rust.config.js --only salfanet-rust
 *
 * Listens on 127.0.0.1 (default port 3002, RUST_BACKEND_PORT).
 */
const APP_DIR = process.env.APP_DIR || '/opt/salfanet-rust';

module.exports = {
  apps: [
    {
      name: 'salfanet-rust',
      script: 'deploy/rust-run.sh',
      interpreter: 'bash',
      cwd: APP_DIR,
      instances: 1,
      exec_mode: 'fork',
      watch: false,
      max_memory_restart: '300M',
      env: {
        APP_DIR,
        TZ: 'Asia/Jakarta',
      },
      error_file: './logs/rust-error.log',
      out_file: './logs/rust-out.log',
      log_date_format: 'YYYY-MM-DD HH:mm:ss Z',
      merge_logs: true,
      autorestart: true,
      max_restarts: 10,
      min_uptime: '10s',
      restart_delay: 3000,
    },
  ],
};
