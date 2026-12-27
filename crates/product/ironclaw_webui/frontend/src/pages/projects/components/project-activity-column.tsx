import { useT } from "../../../lib/i18n";
import { Panel } from "../../../design-system/primitives";
import { Button } from "../../../design-system/button";
import {
  formatProjectRelativeTime,
  threadPresentation,
} from "../lib/projects-presenters";

export function ProjectActivityColumn({
  threads,
  selectedThreadId,
  onSelectThread,
  onNewConversation,
  isStartingConversation,
}) {
  const t = useT();
  const sortedThreads = [...threads].sort(
    (a, b) =>
      new Date(b.updated_at || b.created_at).getTime() -
      new Date(a.updated_at || a.created_at).getTime(),
  );

  return (
    <Panel className="p-4 sm:p-5">
      <div className="flex flex-wrap items-start justify-between gap-3">
        <div>
          <div className="font-mono text-[11px] uppercase tracking-[0.16em] text-iron-300">{t("projects.activity.label")}</div>
          <h2 className="mt-2 text-2xl font-semibold tracking-tight text-white">{t("projects.activity.title")}</h2>
        </div>
        {onNewConversation &&
        (
          <Button onClick={onNewConversation} disabled={isStartingConversation}>
            {isStartingConversation ? t("projects.activity.starting") : t("projects.activity.newConversation")}
          </Button>
        )}
      </div>

      <div className="mt-5 space-y-3">
        {sortedThreads.length
          ? sortedThreads.slice(0, 18).map((thread) => {
              const presentation = threadPresentation(thread, t);
              return (
                <button
                  key={thread.id}
                  onClick={() => onSelectThread(thread.id)}
                  className={[
                    "w-full rounded-[20px] border p-4 text-left",
                    selectedThreadId === thread.id
                      ? "border-signal/35 bg-signal/10"
                      : "border-white/10 bg-white/[0.025] hover:border-signal/25 hover:bg-white/[0.045]",
                  ].join(" ")}
                >
                  <div className="truncate text-base font-semibold text-white">{presentation.title}</div>
                  <div className="mt-1 text-xs uppercase tracking-[0.16em] text-iron-400">{presentation.subtitle}</div>
                  <div className="mt-4 font-mono text-[11px] uppercase tracking-[0.14em] text-iron-400">
                    {formatProjectRelativeTime(thread.updated_at || thread.created_at, t)}
                  </div>
                </button>
              );
            })
          : (
              <div className="rounded-[20px] border border-dashed border-white/10 px-4 py-8 text-sm leading-6 text-iron-300">
                {t("projects.activity.empty")}
              </div>
            )}
      </div>
    </Panel>
  );
}
