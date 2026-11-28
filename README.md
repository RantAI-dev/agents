# RantAI Agents v2

Multi-tenant AI workspace platform: **100% Rust backend** (`backend/`, decoupled vertical crates + `agents-server`/`agents-worker`/`agents-eval`) + **Vite / React 19 / TanStack Router + Bun static SPA** (`frontend/`, mobile-ready shared contracts and DOM-free API client).

- Master Architecture Blueprint: [docs/design/master-architecture-blueprint.md](docs/design/master-architecture-blueprint.md)
- Wire & Data Conventions: [docs/conventions.md](docs/conventions.md)
- Agent & Contributor Rules: [AGENTS.md](AGENTS.md)

## Quick Start

```bash
# 1. Start PostgreSQL 18 (pgvector 0.8 + 3-role RLS) and Redis
docker compose up -d
cp .env.example .env

# 2. Install frontend deps and run the single verification gate
(cd frontend && bun install)
set -a && source .env && set +a
scripts/check.sh
```
