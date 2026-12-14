# Machines — Design Lab

A standalone Vue 3 + Vite app for prototyping the Machines page redesign. It imports
the **real** MetroDeck design tokens (`src/styles/tokens.css`, `global.css`) and runs
against mock fleet data, so concepts can be judged in the actual visual language
without touching the daemon, the store, or the shipped app.

```bash
cd ui
npm run design          # http://<host>:5180  (binds 0.0.0.0 — LAN & Tailscale reachable)
npm run design:build    # static build to design/dist
```

Typecheck it separately (it is deliberately outside the app's `tsconfig.json`
`include`, so a half-finished concept can never break `npm run build`):

```bash
npx vue-tsc --noEmit -p design/tsconfig.json
```

## Concepts

| Tab | Idea |
|---|---|
| Baseline (today) | Today's `InfraMonitorView` reduced to the same mock data, for honest A/B |
| A · Fleet Console | One list + faceted rail + sticky detail pane |
| B · Capacity Grid | Familiar cards, but a fixed 4-slot anatomy and real capacity |
| C · Operator Table | Sortable table; sort by free cores to pick an offload target |

The lab chrome offers dark/light, all eight theme presets, and viewport framing
(1440 / 1180 / 820 / 412) so each concept can be checked responsively.

## Layout

```
design/
  DesignApp.vue      lab chrome: concept tabs, theme/preset/viewport, design notes
  concepts/          one SFC per concept
  components/        shared primitives (icons, meters, sparkline, stat tile, state chip)
  mock/fleet.ts      12-machine mock fleet: healthy, degraded, offline, installing, failed, UPS
```

## Colour rule worth keeping

MetroDeck's accent indigo `#8B7DFF` and cyan `#58B4FF` are only **ΔE 14.3** apart to
normal vision — below the 15 floor. State must therefore never be carried by those two
colours alone. Every state chip in the lab pairs a dot with its text label, and status
hues stay reserved for status (never reused as a category colour).

Nothing here ships. Promote a concept by porting it into `src/views/InfraMonitorView.vue`.
