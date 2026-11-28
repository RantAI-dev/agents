#!/usr/bin/env bash
# Live load + concurrency smoke test. Bun fans out 20 workers; every worker
# hits health, plans, capabilities, chat SSE and the same idempotent checkout.
# Fails on unexpected 5xx, p95 over budget, or more than one orderId.
set -euo pipefail
cd "$(git rev-parse --show-toplevel)"

BASE_URL="${BASE_URL:-http://127.0.0.1:8080}"
ORIGIN="${ORIGIN:-http://localhost:5173}"
AUTH_TOKEN="${AUTH_TOKEN:-${ACCESS_TOKEN:-local-dev-smoke}}"
CHAT_ID="${CHAT_ID:-00000000-0000-7000-8000-000000000001}"
LOAD_P95_BUDGET_MS="${LOAD_P95_BUDGET_MS:-2000}"
IDEMPOTENCY_KEY="${IDEMPOTENCY_KEY:-smoke-$(date +%s)}"
export BASE_URL ORIGIN AUTH_TOKEN CHAT_ID LOAD_P95_BUDGET_MS IDEMPOTENCY_KEY

if ! command -v bun >/dev/null 2>&1; then
  echo "load-smoke: bun is required (https://bun.sh)" >&2
  exit 1
fi

tmp_dir="${TMPDIR:-/tmp/opencode}"
mkdir -p "$tmp_dir"
script="$(mktemp "$tmp_dir/load-smoke.XXXXXX.mjs")"
trap 'rm -f "$script"' EXIT
cat > "$script" <<'JS'
const base = process.env.BASE_URL.replace(/\/+$/, "");
const origin = process.env.ORIGIN;
const token = process.env.AUTH_TOKEN;
const chatId = process.env.CHAT_ID;
const budget = Number(process.env.LOAD_P95_BUDGET_MS || "2000");
const idemKey = process.env.IDEMPOTENCY_KEY;

const headers = {
  Origin: origin,
  Authorization: `Bearer ${token}`,
  Accept: "application/json",
};
const latencies = [];
const orderIds = new Set();
const unexpected = [];
let total = 0;
let errors = 0;
let serverErrors = 0;
let transportErrors = 0;

const round = (value) => Math.round(value * 10) / 10;

async function call(label, path, options = {}) {
  const started = performance.now();
  try {
    const response = await fetch(`${base}${path}`, {
      method: options.method || "GET",
      headers: { ...headers, ...(options.headers || {}) },
      body: options.body,
      signal: AbortSignal.timeout(10000),
    });
    if (response.status >= 500) {
      serverErrors += 1;
      unexpected.push(`${label}: HTTP ${response.status}`);
    }
    if (response.status >= 400) errors += 1;

    if (options.sse) {
      const reader = response.body && response.body.getReader();
      if (reader) {
        try {
          await Promise.race([
            reader.read(),
            new Promise((resolve) => setTimeout(resolve, 1500)),
          ]);
        } finally {
          await reader.cancel().catch(() => {});
        }
      }
    } else {
      const text = await response.text();
      if (label === "checkout" && response.ok) {
        try {
          const body = JSON.parse(text);
          if (body && typeof body.orderId === "string") orderIds.add(body.orderId);
        } catch {
          unexpected.push("checkout: malformed JSON response");
        }
      }
    }
  } catch (error) {
    errors += 1;
    transportErrors += 1;
    unexpected.push(`${label}: ${String(error && error.message ? error.message : error)}`);
  } finally {
    latencies.push(performance.now() - started);
    total += 1;
  }
}

function percentile(values, quantile) {
  if (values.length === 0) return 0;
  const sorted = values.slice().sort((left, right) => left - right);
  const rank = Math.max(1, Math.ceil(quantile * sorted.length));
  return sorted[Math.min(sorted.length, rank) - 1];
}

async function worker(index) {
  await call("health", "/v1/health");
  await call("plans", "/v1/billing/plans");
  await call("capabilities", "/v1/me/capabilities");
  await call("messages-sse", `/v1/chats/${chatId}/messages`, {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      Accept: "text/event-stream",
    },
    body: JSON.stringify({ content: `load smoke ${index}` }),
    sse: true,
  });
  await call("checkout", "/v1/billing/checkout", {
    method: "POST",
    headers: {
      "Content-Type": "application/json",
      "Idempotency-Key": idemKey,
    },
    body: JSON.stringify({ kind: "plan", tier: "lite" }),
  });
}

await Promise.all(Array.from({ length: 20 }, (_, index) => worker(index)));

const p50 = percentile(latencies, 0.5);
const p95 = percentile(latencies, 0.95);
const p99 = percentile(latencies, 0.99);
const report = {
  baseUrl: base,
  workers: 20,
  totalRequests: total,
  errors,
  serverErrors,
  transportErrors,
  p50Ms: round(p50),
  p95Ms: round(p95),
  p99Ms: round(p99),
  budgetMs: budget,
  distinctOrderIds: orderIds.size,
  unexpected: unexpected.slice(0, 10),
};
console.log(
  `load-smoke: total=${total} errors=${errors} 5xx=${serverErrors} distinctOrderIds=${orderIds.size}`,
);
console.log(
  `load-smoke: p50=${p50.toFixed(1)}ms p95=${p95.toFixed(1)}ms p99=${p99.toFixed(1)}ms budget=${budget}ms`,
);
console.log(JSON.stringify(report));

const problems = [];
if (serverErrors > 0) problems.push(`${serverErrors} unexpected 5xx`);
if (transportErrors > 0) problems.push(`${transportErrors} transport failures`);
if (p95 > budget) problems.push(`p95 ${p95.toFixed(1)}ms exceeds ${budget}ms`);
if (orderIds.size > 1) problems.push(`${orderIds.size} distinct orderId values`);
if (problems.length > 0) {
  console.error(`load-smoke: FAIL — ${problems.join("; ")}`);
  process.exit(1);
}
console.log("load-smoke: PASS");
JS

bun "$script"
