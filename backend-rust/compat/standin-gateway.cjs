// Loaded into the legacy server only (NODE_OPTIONS=--require), for writes-payment-create.mjs: calls to the four
// payment gateways go to the stand-in on 127.0.0.1:3202 instead. The legacy code itself is not changed.
const http = require('node:http');
const https = require('node:https');

const HOSTS = new Set(['app.midtrans.com', 'app.sandbox.midtrans.com', 'api.xendit.co', 'passport.duitku.com', 'sandbox.duitku.com', 'tripay.co.id']);
const PORT = 3202;

const realFetch = globalThis.fetch;
globalThis.fetch = function standinFetch(input, init) {
  const url = new URL(typeof input === 'string' || input instanceof URL ? input : input.url);
  if (!HOSTS.has(url.hostname)) return realFetch(input, init);
  return realFetch(`http://127.0.0.1:${PORT}/legacy/${url.hostname}${url.pathname}${url.search}`, init);
};

const realRequest = https.request;
https.request = function standinRequest(...args) {
  const [options, ...rest] = args;
  const host = typeof options === 'object' && !(options instanceof URL) ? options.hostname || options.host : null;
  if (!HOSTS.has(host)) return realRequest.apply(this, args);
  const headers = { ...options.headers };
  delete headers.host;
  delete headers.Host;
  return http.request({ ...options, protocol: 'http:', hostname: '127.0.0.1', host: '127.0.0.1', port: PORT, path: `/legacy/${host}${options.path}`, agent: undefined, headers }, ...rest);
};
