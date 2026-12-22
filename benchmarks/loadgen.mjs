// External keep-alive HTTP/1.1 load generator for reproducible Sadeh benchmarks.
// Runs in a separate process from Python/Node/Rust servers to avoid GIL self-contention.
import http from "node:http";

const port = Number(process.argv[2]);
const path = process.argv[3];
const concurrency = Number(process.argv[4] || 32);
const total = Number(process.argv[5] || 20000);
const encMode = process.argv[6] || "";

const agent = new http.Agent({ keepAlive: true, maxSockets: concurrency });
const headers =
  encMode === "gzip"
    ? { "Accept-Encoding": "gzip" }
    : encMode === "br"
      ? { "Accept-Encoding": "br" }
      : {};
let sent = 0;
let errors = 0;
let totalBytes = 0;
const lats = new Float64Array(total);

function one(idx, record) {
  return new Promise((resolve) => {
    const t0 = performance.now();
    const req = http.request(
      { host: "127.0.0.1", port, path, method: "GET", agent, headers },
      (res) => {
        let len = 0;
        res.on("data", (chunk) => {
          len += chunk.length;
        });
        res.on("end", () => {
          if (res.statusCode !== 200) errors++;
          if (record) {
            lats[idx] = performance.now() - t0;
            totalBytes += len;
          }
          resolve();
        });
      }
    );
    req.on("error", () => {
      errors++;
      if (record) lats[idx] = performance.now() - t0;
      resolve();
    });
    req.end();
  });
}

// Warmup
for (let i = 0; i < 300; i++) await one(0, false);

const start = performance.now();
async function worker() {
  while (true) {
    const idx = sent++;
    if (idx >= total) return;
    await one(idx, true);
  }
}

await Promise.all(Array.from({ length: concurrency }, worker));
const elapsedS = (performance.now() - start) / 1000;
agent.destroy();

const sorted = Array.from(lats).sort((a, b) => a - b);
const pct = (p) =>
  sorted[Math.min(sorted.length - 1, Math.round((p / 100) * (sorted.length - 1)))];

console.log(
  JSON.stringify({
    path,
    encoding: encMode || "identity",
    concurrency,
    requests: total,
    errors,
    avg_bytes: Number((totalBytes / total).toFixed(1)),
    elapsed_s: Number(elapsedS.toFixed(3)),
    rps: Number((total / elapsedS).toFixed(1)),
    p50_ms: Number(pct(50).toFixed(3)),
    p95_ms: Number(pct(95).toFixed(3)),
    p99_ms: Number(pct(99).toFixed(3)),
  })
);
