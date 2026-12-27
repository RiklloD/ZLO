import { interpolateParams } from "../../../lib/i18n-format";

function tx(t, key, params = {}, fallback = key) {
  return typeof t === "function" ? t(key, params) : interpolateParams(fallback, params);
}

function formatEnumLabel(value, t, { labels, keyPrefix }) {
  const key = String(value || "unknown").toLowerCase();
  const fallback = labels[key];
  return fallback ? tx(t, `${keyPrefix}.${key}`, {}, fallback) : String(value);
}

const PROJECT_STATE_LABELS = {
  active: "Active",
  archived: "Archived",
  unknown: "Unknown",
};

const PROJECT_ROLE_LABELS = {
  owner: "Owner",
  editor: "Editor",
  viewer: "Viewer",
  unknown: "Unknown",
};

export function formatProjectDate(iso, t, options = {}) {
  if (!iso) return tx(t, "projects.date.notAvailable", {}, "Not available");
  return new Date(iso).toLocaleString([], {
    month: "short",
    day: "numeric",
    hour: "2-digit",
    minute: "2-digit",
    ...options,
  });
}

export function formatProjectRelativeTime(iso, t) {
  if (!iso) return tx(t, "projects.relative.noActivity", {}, "No recent activity");

  const date = new Date(iso);
  const diff = Date.now() - date.getTime();
  const absDiff = Math.abs(diff);
  const future = diff < 0;

  if (absDiff < 60_000) {
    return future
      ? tx(t, "projects.relative.inUnderMinute", {}, "in under a minute")
      : tx(t, "projects.relative.justNow", {}, "just now");
  }
  if (absDiff < 3_600_000) {
    const minutes = Math.floor(absDiff / 60_000);
    return future
      ? tx(t, "projects.relative.inMinutes", { count: minutes }, "in {count}m")
      : tx(t, "projects.relative.minutesAgo", { count: minutes }, "{count}m ago");
  }
  if (absDiff < 86_400_000) {
    const hours = Math.floor(absDiff / 3_600_000);
    return future
      ? tx(t, "projects.relative.inHours", { count: hours }, "in {count}h")
      : tx(t, "projects.relative.hoursAgo", { count: hours }, "{count}h ago");
  }

  const days = Math.floor(absDiff / 86_400_000);
  return future
    ? tx(t, "projects.relative.inDays", { count: days }, "in {count}d")
    : tx(t, "projects.relative.daysAgo", { count: days }, "{count}d ago");
}

export function projectStateTone(state) {
  return state === "active" ? "success" : "muted";
}

export function formatProjectState(state, t) {
  return formatEnumLabel(state, t, {
    labels: PROJECT_STATE_LABELS,
    keyPrefix: "projects.status",
  });
}

export function formatProjectRole(role, t) {
  return formatEnumLabel(role, t, {
    labels: PROJECT_ROLE_LABELS,
    keyPrefix: "projects.projectRole",
  });
}

export function threadPresentation(thread, t) {
  return {
    title:
      thread?.title ||
      tx(t, "projects.thread.generatedTitle", { id: (thread?.id || "").slice(0, 8) }, "Thread {id}"),
    subtitle: tx(t, "projects.thread.generic", {}, "Thread"),
  };
}

export function summarizeOverview(overview) {
  const counts = overview?.lifecycleCounts;

  return {
    totalProjects: counts?.total ?? 0,
    activeProjects: counts?.active ?? 0,
    archivedProjects: counts?.archived ?? 0,
  };
}
