import type { ReactNode } from "react";

interface MarkdownContentProps {
  text: string;
  className?: string;
}

const INLINE_PATTERN =
  /(\[[^\]]+\]\([^)]+\)|`[^`]+`|\*\*[^*]+\*\*)/g;

function renderInline(line: string, keyPrefix: string): ReactNode[] {
  const nodes: ReactNode[] = [];
  let lastIndex = 0;
  let matchIndex = 0;

  INLINE_PATTERN.lastIndex = 0;
  let match: RegExpExecArray | null;
  while ((match = INLINE_PATTERN.exec(line)) !== null) {
    if (match.index > lastIndex) {
      nodes.push(line.slice(lastIndex, match.index));
    }
    const token = match[0];
    const key = `${keyPrefix}-${matchIndex++}`;

    if (token.startsWith("**") && token.endsWith("**")) {
      nodes.push(<strong key={key}>{token.slice(2, -2)}</strong>);
    } else if (token.startsWith("`") && token.endsWith("`")) {
      nodes.push(
        <code key={key} className="md-inline-code">
          {token.slice(1, -1)}
        </code>,
      );
    } else if (token.startsWith("[")) {
      const sep = token.indexOf("](");
      const label = token.slice(1, sep);
      const href = token.slice(sep + 2, -1).trim();
      if (href.startsWith("https://") || href.startsWith("http://")) {
        nodes.push(
          <a
            key={key}
            href={href}
            target="_blank"
            rel="noopener noreferrer"
            className="md-link"
          >
            {label}
          </a>,
        );
      } else {
        nodes.push(
          <span key={key} className="md-file-ref">
            {label}
          </span>,
        );
      }
    } else {
      nodes.push(token);
    }
    lastIndex = match.index + token.length;
  }

  if (lastIndex < line.length) {
    nodes.push(line.slice(lastIndex));
  }
  return nodes;
}

/**
 * Pure React, zero-dependency, XSS-safe Markdown renderer.
 * Avoids innerHTML, inline styles, and raw file:// URL leakage.
 */
export function MarkdownContent({ text, className }: MarkdownContentProps) {
  const lines = text.replace(/\r\n?/g, "\n").split("\n");
  const blocks: ReactNode[] = [];
  let i = 0;
  let blockIndex = 0;

  while (i < lines.length) {
    const rawLine = lines[i] ?? "";
    const trimmed = rawLine.trim();

    if (trimmed === "") {
      i++;
      continue;
    }

    // Fenced code block
    if (trimmed.startsWith("```")) {
      const codeLines: string[] = [];
      i++;
      while (i < lines.length && !(lines[i] ?? "").trim().startsWith("```")) {
        codeLines.push(lines[i] ?? "");
        i++;
      }
      if (i < lines.length) i++;
      blocks.push(
        <pre key={`b-${blockIndex++}`} className="code-block">
          <code>{codeLines.join("\n")}</code>
        </pre>,
      );
      continue;
    }

    // Headings (rendered as styled divs to preserve page landmark hierarchy)
    const headingMatch = /^(#{1,4})\s+(.*)$/.exec(trimmed);
    if (headingMatch) {
      const level = headingMatch[1]?.length ?? 1;
      const content = headingMatch[2] ?? "";
      const cls = level === 1 ? "md-h1" : level === 2 ? "md-h2" : "md-h3";
      const key = `b-${blockIndex++}`;
      blocks.push(
        <div key={key} className={cls}>
          {renderInline(content, key)}
        </div>,
      );
      i++;
      continue;
    }

    // Unordered list
    if (/^[-*]\s+/.test(trimmed)) {
      const items: ReactNode[] = [];
      const key = `b-${blockIndex++}`;
      while (i < lines.length) {
        const l = (lines[i] ?? "").trim();
        const m = /^[-*]\s+(.*)$/.exec(l);
        if (!m) break;
        items.push(<li key={`${key}-${items.length}`}>{renderInline(m[1] ?? "", `${key}-${items.length}`)}</li>);
        i++;
      }
      blocks.push(
        <ul key={key} className="md-list">
          {items}
        </ul>,
      );
      continue;
    }

    // Ordered list
    if (/^\d+\.\s+/.test(trimmed)) {
      const items: ReactNode[] = [];
      const key = `b-${blockIndex++}`;
      while (i < lines.length) {
        const l = (lines[i] ?? "").trim();
        const m = /^\d+\.\s+(.*)$/.exec(l);
        if (!m) break;
        items.push(<li key={`${key}-${items.length}`}>{renderInline(m[1] ?? "", `${key}-${items.length}`)}</li>);
        i++;
      }
      blocks.push(
        <ol key={key} className="md-list">
          {items}
        </ol>,
      );
      continue;
    }

    // Paragraph (collect consecutive plain lines)
    const paraLines: string[] = [];
    while (i < lines.length) {
      const l = (lines[i] ?? "").trim();
      if (
        l === "" ||
        l.startsWith("```") ||
        /^#{1,4}\s+/.test(l) ||
        /^[-*]\s+/.test(l) ||
        /^\d+\.\s+/.test(l)
      ) {
        break;
      }
      paraLines.push(l);
      i++;
    }
    const key = `b-${blockIndex++}`;
    blocks.push(
      <p key={key} className="md-paragraph">
        {renderInline(paraLines.join(" "), key)}
      </p>,
    );
  }

  return <div className={className ? `md-prose ${className}` : "md-prose"}>{blocks}</div>;
}
