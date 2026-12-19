// A TLS front for running live.mjs against a local server, as kamal-proxy fronts the app in
// production: HTTPS on LISTEN_PORT with the certificate in TLS_CERT/TLS_KEY, each request passed
// to TARGET (http://host:port) with the Host header kept, the client's address appended to
// X-Forwarded-For and X-Forwarded-Proto set to https (Go's ReverseProxy SetXForwarded).
// Rails' forgery protection compares the Origin with https://<host>, so a browser on plain
// http://localhost cannot post a form to the production config; through this it can.
// EDGE_ADDRESS, when set, is the address appended in place of the client's: what production's
// X-Forwarded-For carries when the CDN reaches the server over IPv6 (e.g. 2a06:98c0:3600::103).
//
//   TLS_CERT=cert.pem TLS_KEY=key.pem LISTEN_PORT=8443 TARGET=http://127.0.0.1:8080 node https-proxy.mjs
//
// For local and CI checks only.
import https from "node:https";
import http from "node:http";
import { readFileSync } from "node:fs";

const target = new URL(process.env.TARGET || "http://127.0.0.1:8080");
const port = Number(process.env.LISTEN_PORT || 8443);

const server = https.createServer(
  { cert: readFileSync(process.env.TLS_CERT), key: readFileSync(process.env.TLS_KEY) },
  (req, res) => {
    const headers = { ...req.headers };
    const client = process.env.EDGE_ADDRESS || (req.socket.remoteAddress || "").replace(/^::ffff:/, "");
    headers["x-forwarded-for"] = headers["x-forwarded-for"] ? `${headers["x-forwarded-for"]}, ${client}` : client;
    headers["x-forwarded-proto"] = "https";
    const upstream = http.request(
      { host: target.hostname, port: target.port, method: req.method, path: req.url, headers },
      (answer) => {
        res.writeHead(answer.statusCode, answer.rawHeaders);
        answer.pipe(res);
      }
    );
    upstream.on("error", (error) => {
      res.writeHead(502, { "content-type": "text/plain" });
      res.end(`https-proxy: ${error.message}\n`);
    });
    req.pipe(upstream);
  }
);
server.listen(port, () => console.log(`https-proxy: https://localhost:${port} -> ${target.origin}`));
