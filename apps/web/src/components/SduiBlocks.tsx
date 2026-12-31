import { useState } from "react";
import type { SduiActionButton, SduiBlock, SduiCardSpec } from "@gesang/sdk";
import { MarkdownContent } from "./MarkdownContent.js";

interface SduiCardProps {
  card: SduiCardSpec;
  onAction: (action: SduiActionButton, formValues: Record<string, string>) => Promise<void>;
}

export function SduiCard({ card, onAction }: SduiCardProps) {
  const [formValues, setFormValues] = useState<Record<string, string>>({});
  const [busyLabel, setBusyLabel] = useState<string | null>(null);
  const [actionMessage, setActionMessage] = useState<string | null>(null);
  const [actionError, setActionError] = useState<string | null>(null);

  async function runAction(action: SduiActionButton) {
    setBusyLabel(action.label);
    setActionError(null);
    setActionMessage(null);
    try {
      await onAction(action, formValues);
      setActionMessage(`${action.label} completed.`);
    } catch (err) {
      setActionError(err instanceof Error ? err.message : "Action failed");
    } finally {
      setBusyLabel(null);
    }
  }

  return (
    <section className="card sdui-card" aria-label={card.title}>
      <div className="section-head">
        <div>
          <h3>{card.title}</h3>
          {card.subtitle ? <p className="muted-copy">{card.subtitle}</p> : null}
        </div>
      </div>

      <div className="sdui-blocks">
        {card.blocks.map((block, index) => (
          <SduiBlockView
            key={`${card.id}-${block.kind}-${index}`}
            block={block}
            formValues={formValues}
            busyLabel={busyLabel}
            onFieldChange={(id, value) =>
              setFormValues((prev) => ({ ...prev, [id]: value }))
            }
            onAction={runAction}
          />
        ))}
      </div>

      {actionMessage ? (
        <p className="status-inline ok" role="status">
          {actionMessage}
        </p>
      ) : null}
      {actionError ? (
        <p className="status-inline err" role="alert">
          {actionError}
        </p>
      ) : null}
    </section>
  );
}

interface SduiBlockViewProps {
  block: SduiBlock;
  formValues: Record<string, string>;
  busyLabel: string | null;
  onFieldChange: (id: string, value: string) => void;
  onAction: (action: SduiActionButton) => Promise<void>;
}

function SduiBlockView({
  block,
  formValues,
  busyLabel,
  onFieldChange,
  onAction,
}: SduiBlockViewProps) {
  switch (block.kind) {
    case "section_header":
      return (
        <div className="sdui-header">
          <h4>{block.title}</h4>
          {block.subtitle ? <p className="muted-copy">{block.subtitle}</p> : null}
        </div>
      );
    case "markdown_text":
      return <MarkdownContent text={block.markdown} />;
    case "key_value_grid":
      return (
        <dl className="sdui-kv-grid">
          {block.items.map((item, idx) => (
            <div key={`${item.key}-${idx}`} className="sdui-kv-item">
              <dt>{item.key}</dt>
              <dd>{item.value}</dd>
            </div>
          ))}
        </dl>
      );
    case "status_badge_row":
      return (
        <div className="chip-row">
          {block.badges.map((badge, idx) => {
            const toneClass =
              badge.tone === "warn"
                ? "tag tag-warn"
                : badge.tone === "err"
                  ? "tag tag-err"
                  : badge.tone === "ok"
                    ? "tag tag-ok"
                    : "tag";
            return (
              <span key={`${badge.label}-${idx}`} className={toneClass}>
                {badge.label}
              </span>
            );
          })}
        </div>
      );
    case "text_input":
      return (
        <label className="field-label">
          <span>{block.label}</span>
          {block.multiline ? (
            <textarea
              className="input"
              rows={3}
              value={formValues[block.id] ?? ""}
              placeholder={block.placeholder ?? ""}
              onChange={(ev) => onFieldChange(block.id, ev.target.value)}
            />
          ) : (
            <input
              type="text"
              className="input"
              value={formValues[block.id] ?? ""}
              placeholder={block.placeholder ?? ""}
              onChange={(ev) => onFieldChange(block.id, ev.target.value)}
            />
          )}
        </label>
      );
    case "choice_group":
      return (
        <div className="sdui-choice-group" role="group" aria-label={block.label}>
          <span className="field-label-text">{block.label}</span>
          <div className="chip-row">
            {block.options.map((opt) => {
              const selected = (formValues[block.id] ?? "") === opt.id;
              return (
                <button
                  key={opt.id}
                  type="button"
                  className={selected ? "chip active" : "chip"}
                  aria-pressed={selected}
                  onClick={() => onFieldChange(block.id, opt.id)}
                >
                  {opt.label}
                </button>
              );
            })}
          </div>
        </div>
      );
    case "action_row":
      return (
        <div className="sdui-action-row">
          {block.actions.map((act, idx) => (
            <button
              key={`${act.label}-${idx}`}
              type="button"
              className={
                act.tone === "danger"
                  ? "btn btn-danger"
                  : act.tone === "primary"
                    ? "btn btn-primary"
                    : "btn"
              }
              disabled={busyLabel !== null}
              onClick={() => void onAction(act)}
            >
              {busyLabel === act.label ? "Running..." : act.label}
            </button>
          ))}
        </div>
      );
    case "collapsible_group":
      return (
        <details className="sdui-collapsible">
          <summary>{block.title}</summary>
          <div className="sdui-blocks">
            {block.blocks.map((nested, idx) => (
              <SduiBlockView
                key={`${block.title}-${nested.kind}-${idx}`}
                block={nested}
                formValues={formValues}
                busyLabel={busyLabel}
                onFieldChange={onFieldChange}
                onAction={onAction}
              />
            ))}
          </div>
        </details>
      );
  }
}
