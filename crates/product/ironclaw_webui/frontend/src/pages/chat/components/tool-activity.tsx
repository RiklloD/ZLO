import { Icon } from "../../../design-system/icons";
import React from "react";
import { useT } from "../../../lib/i18n";

/* Status dot colour by tool status. Running shows the breathing dot (a no-op
   under the static motion policy, matching the Badge component's approach). */
const DOT_STYLE = {
  running: "bg-[var(--v2-accent)] animate-[v2-breathe_1.6s_ease-in-out_infinite]",
  success: "bg-[var(--v2-positive-text)]",
  declined: "bg-iron-400",
  error: "bg-[var(--v2-danger-text)]",
};

const STATUS_LABEL_KEY = {
  success: "tool.statusOk",
  declined: "tool.statusDeclined",
  error: "tool.statusError",
  running: "tool.statusRunning",
};
const PRE_WRAP_CLASS =
  "v2-wrap-anywhere max-w-full overflow-x-auto whitespace-pre-wrap rounded bg-iron-900 p-2 font-mono";

function statusLabelKey(status) {
  return STATUS_LABEL_KEY[status] || STATUS_LABEL_KEY.running;
}

export function ToolActivity({ activity, nested = false }) {
  const t = useT();
  const {
    toolName,
    toolStatus,
    toolDetail,
    toolError,
    toolParameters,
  } = activity;

  const [expanded, setExpanded] = React.useState(
    toolStatus === "error" || toolStatus === "declined",
  );
  React.useEffect(() => {
    if (toolStatus === "error" || toolStatus === "declined") setExpanded(true);
  }, [toolStatus]);

  const dotClass = DOT_STYLE[toolStatus] || DOT_STYLE.running;
  const controlsId = React.useId();

  const row = (
    <button
      type="button"
      onClick={() => setExpanded((v) => !v)}
      aria-expanded={expanded ? "true" : "false"}
      aria-controls={controlsId}
      data-testid="tool-activity-toggle"
      className="v2-button flex w-full min-w-0 items-center gap-2.5 border-0 border-b border-iron-700/40 bg-transparent px-1 py-2 text-left text-sm"
    >
      <span className={["h-2 w-2 shrink-0 rounded-full", dotClass].join(" ")} />
      <span className="shrink-0 font-mono text-[11px] uppercase tracking-wide text-iron-300"
        >{t(statusLabelKey(toolStatus))}</span
      >
      <span className="min-w-0 truncate font-mono text-[13px] font-medium text-iron-100"
        >{toolName}</span
      >
      {toolDetail &&
      (<span className="min-w-0 truncate font-mono text-xs text-iron-400"
        >{toolDetail}</span
      >)}
      <span className="ml-auto flex shrink-0 items-center gap-2">
        <Icon
          name="chevron"
          className={["h-3.5 w-3.5 text-iron-400", expanded ? "rotate-180" : ""].join(" ")}
        />
      </span>
    </button>
  );

  return (
    <div
      className={nested ? "min-w-0 max-w-full" : "flex min-w-0 max-w-full gap-3"}
      data-testid="tool-activity-card"
      data-tool-name={toolName || ""}
      data-tool-status={toolStatus || ""}
    >
      {!nested &&
      (
        <div
          className="flex h-8 w-8 shrink-0 items-center justify-center rounded-full border border-white/10 bg-iron-800 text-iron-100"
        >
          <Icon name="tool" className="h-4 w-4" />
        </div>
      )}
      <div className={nested ? "min-w-0 flex-1" : "min-w-0 flex-1 v2-chat-readable-width"}>
        {row}
        {expanded &&
        (<ToolDetailPanel
          controlsId={controlsId}
          toolDetail={toolDetail}
          toolParameters={toolParameters}
          toolError={toolError}
          toolStatus={toolStatus}
        />)}
      </div>
    </div>
  );
}

/* Tabbed Panel — Details / Parameters / Error. Only tabs that have content
   are shown; the first available tab is selected by default (Error first
   when present so failures surface immediately). A tool's output is never
   presented here: the card shows what was called and with what, and the
   durable record keeps the output for diagnostics. */
function ToolDetailPanel({
  controlsId,
  toolDetail,
  toolParameters,
  toolError,
  toolStatus,
}) {
  const t = useT();
  const tabs = React.useMemo(() => {
    const next = [];
    if (toolError) {
      next.push({
        id: toolStatus === "declined" ? "declined" : "error",
        label: toolStatus === "declined" ? t("tool.tabDeclined") : t("tool.tabError"),
      });
    }
    if (toolDetail) next.push({ id: "details", label: t("tool.tabDetails") });
    if (toolParameters) next.push({ id: "params", label: t("tool.tabParameters") });
    return next;
  }, [t, toolError, toolDetail, toolParameters, toolStatus]);

  const [activeState, setActive] = React.useState(null);
  const active = activeState && tabs.some((tab) => tab.id === activeState)
    ? activeState
    : tabs[0]?.id;
  React.useEffect(() => {
    if (toolError) setActive(toolStatus === "declined" ? "declined" : "error");
  }, [toolError, toolStatus]);

  if (tabs.length === 0) {
    return (
      <div
        id={controlsId}
        className="v2-wrap-anywhere rounded-b-lg border-x border-b border-iron-700/40 bg-iron-950 px-3 py-2 font-mono text-xs text-iron-400"
      >
        {t("tool.noDetail")}
      </div>
    );
  }

  return (
    <div
      id={controlsId}
      data-testid="tool-activity-detail"
      className="min-w-0 overflow-hidden rounded-b-lg border-x border-b border-iron-700/40 bg-iron-950"
    >
      <div className="flex min-w-0 items-center gap-1 overflow-x-auto border-b border-iron-700/40 px-2 pt-1.5">
        {tabs.map(
          (tab) => (
            <button
              type="button"
              key={tab.id}
              onClick={() => setActive(tab.id)}
              className={[
                "v2-button rounded-t-md px-2.5 py-1 font-mono text-[11px]",
                active === tab.id
                  ? "bg-iron-900 text-iron-100"
                  : "text-iron-400 hover:text-iron-200",
              ].join(" ")}
            >
              {tab.label}
            </button>
          )
        )}
        <span className="ml-auto shrink-0 px-1 py-1 font-mono text-[10px] text-[var(--v2-text-muted)]">
          {toolStatus === "error"
            ? t("tool.exitError")
            : toolStatus === "declined"
            ? t("tool.exitDeclined")
            : toolStatus === "running"
            ? t("tool.exitRunning")
            : t("tool.exitOk")}
        </span>
      </div>
      <div className="min-w-0 overflow-hidden p-3 text-xs">
        {active === "details" &&
        (<div className="v2-wrap-anywhere whitespace-pre-wrap text-iron-200">{toolDetail}</div>)}
        {active === "params" &&
        (<pre className={[PRE_WRAP_CLASS, "text-iron-100"].join(" ")}>{toolParameters}</pre>)}
        {(active === "error" || active === "declined") &&
        (<pre
          className={[
            PRE_WRAP_CLASS,
            active === "declined" ? "text-iron-300" : "text-[var(--v2-danger-text)]",
          ].join(" ")}
        >{toolError}</pre>)}
      </div>
    </div>
  );
}
