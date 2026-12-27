import assert from "node:assert/strict";
import { test } from "vitest";
import vm from "node:vm";
import { moduleSourceForVm } from "../../../lib/vm-inline-source";
import { allNativeProps } from "../../../lib/vm-component-harness";

const COPY = {
  "automations.badge.danger": "danger",
  "automations.badge.info": "info",
  "automations.badge.muted": "muted",
  "automations.badge.signal": "signal",
  "automations.badge.success": "success",
  "automations.summary.active": "Active",
  "automations.summary.activeDetail": "Active automations",
  "automations.summary.failures": "Failures",
  "automations.summary.failuresDetail": "Failed recent runs",
  "automations.summary.filterAction": "Filter by {label}",
  "automations.summary.nextRun": "Next run",
  "automations.summary.nextRunDetail": "Soonest scheduled fire",
  "automations.summary.none": "None",
  "automations.summary.running": "Running",
  "automations.summary.runningDetail": "Runs in progress",
  "automations.summary.scheduled": "Scheduled",
  "automations.summary.scheduledDetail": "Scheduled automations",
};

function sourceForTest() {
  return `${moduleSourceForVm(new URL("./automations-summary-strip.tsx", import.meta.url))}\nglobalThis.__testExports = { AutomationsSummaryStrip };`;
}

function t(key, vars = {}) {
  return (COPY[key] || key).replace(/\{(\w+)\}/g, (_, name) => String(vars[name] ?? ""));
}

function loadComponent() {
  function Panel() {}
  function StatCard() {}
  const context: vm.Context = {
    globalThis: {},
    Panel,
    StatCard,
    cn: (...parts) => parts.filter(Boolean).join(" "),
    useT: () => t,
  };
  vm.runInNewContext(sourceForTest(), context);
  return context.globalThis.__testExports.AutomationsSummaryStrip;
}

test("summary cards filter all, active, running, and nonzero failures", () => {
  const AutomationsSummaryStrip = loadComponent();
  const selected = [];

  const rendered = AutomationsSummaryStrip({
    summary: {
      scheduled: 5,
      active: 2,
      running: 1,
      failures: 3,
      nextRun: "Jun 24",
    },
    activeFilter: "running",
    onSelectFilter: (filter) => selected.push(filter),
  });

  const buttons = allNativeProps(rendered, "button");
  assert.equal(buttons.length, 4);
  assert.deepEqual(buttons.map((button) => button["aria-pressed"]), [false, false, true, false]);
  assert.deepEqual(buttons.map((button) => button.title), [
    "Filter by Scheduled",
    "Filter by Active",
    "Filter by Running",
    "Filter by Failures",
  ]);

  for (const button of buttons) button.onClick();

  assert.deepEqual(selected, ["all", "active", "running", "failures"]);
});

test("zero-failure summary card is not interactive", () => {
  const AutomationsSummaryStrip = loadComponent();
  const selected = [];

  const rendered = AutomationsSummaryStrip({
    summary: {
      scheduled: 5,
      active: 2,
      running: 1,
      failures: 0,
      nextRun: "Jun 24",
    },
    activeFilter: "all",
    onSelectFilter: (filter) => selected.push(filter),
  });

  const buttons = allNativeProps(rendered, "button");
  assert.equal(buttons.length, 3);

  for (const button of buttons) button.onClick();

  assert.deepEqual(selected, ["all", "active", "running"]);
});
