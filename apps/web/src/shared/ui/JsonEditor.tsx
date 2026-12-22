import { useMemo } from "react";
import styles from "./JsonEditor.module.scss";

function formatJson(value: string) {
  try {
    return JSON.stringify(JSON.parse(value), null, 2);
  } catch {
    return null;
  }
}

export function formatStructuredText(value: string) {
  const whole = formatJson(value);
  if (whole !== null) return whole;

  let changed = false;
  const formatted = value.split("\n").map((line) => {
    const match = /^(\s*data:\s*)(.*)$/.exec(line);
    if (!match || match[2] === "[DONE]") return line;
    const payload = formatJson(match[2]);
    if (payload === null) return line;
    changed = true;
    return `${match[1]}${payload}`;
  }).join("\n");
  return changed ? formatted : value;
}

export function JsonEditor({ value, onChange, readOnly = false, autoFormat = true, detail = false, ariaLabel }: {
  value: string;
  onChange?: (value: string) => void;
  readOnly?: boolean;
  autoFormat?: boolean;
  detail?: boolean;
  ariaLabel: string;
}) {
  const displayValue = useMemo(
    () => (readOnly && autoFormat ? formatStructuredText(value) : value),
    [autoFormat, readOnly, value],
  );

  const format = () => {
    const formatted = formatStructuredText(value);
    if (formatted !== value) onChange?.(formatted);
  };

  return <div className={[styles.root, detail && styles.detail].filter(Boolean).join(" ")}>
    {!readOnly && <div className={styles.toolbar}>
      <button type="button" className={styles.formatButton} onClick={format}>{t("格式化")}</button>
    </div>}
    {readOnly
      ? <pre className={styles.viewer} aria-label={ariaLabel} tabIndex={0}><code>{displayValue}</code></pre>
      : <textarea
          className={styles.editor}
          aria-label={ariaLabel}
          spellCheck={false}
          value={displayValue}
          onChange={(event) => onChange?.(event.target.value)}
          onBlur={() => { if (autoFormat) format(); }}
          onKeyDown={(event) => {
            if (event.key !== "Tab") return;
            event.preventDefault();
            const el = event.currentTarget;
            const start = el.selectionStart;
            const end = el.selectionEnd;
            const next = `${el.value.slice(0, start)}  ${el.value.slice(end)}`;
            onChange?.(next);
            requestAnimationFrame(() => el.setSelectionRange(start + 2, start + 2));
          }}
        />}
  </div>;
}
