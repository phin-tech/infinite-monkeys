// Zero-dependency, XSS-safe structured Markdown parser.
// Produces block/inline AST nodes only — never HTML strings.

export type InlineNode =
  | { type: "text"; text: string }
  | { type: "code"; text: string }
  | { type: "bold"; children: InlineNode[] }
  | { type: "italic"; children: InlineNode[] }
  | { type: "link"; text: InlineNode[]; href: string };

export interface ListItemNode {
  checked: boolean | null;
  children: InlineNode[];
  lineStart: number;
  rawText: string;
}

interface BlockMeta {
  id: string;
  lineStart: number;
  heading: string | null;
  rawText: string;
}

export type BlockNode =
  | (BlockMeta & {
      type: "heading";
      level: 1 | 2 | 3 | 4 | 5 | 6;
      children: InlineNode[];
    })
  | (BlockMeta & {
      type: "paragraph";
      children: InlineNode[];
    })
  | (BlockMeta & {
      type: "list";
      ordered: boolean;
      items: ListItemNode[];
    })
  | (BlockMeta & {
      type: "code";
      lang: string;
      code: string;
    })
  | (BlockMeta & {
      type: "blockquote";
      children: InlineNode[];
    })
  | (BlockMeta & {
      type: "hr";
    })
  | (BlockMeta & {
      type: "image";
      alt: string;
      src: string;
    });

/**
 * Only permit safe image sources: http://, https://, and base64 raster data URLs
 * (png/jpeg/gif/webp). SVG data URLs and all other schemes are rejected.
 */
export function sanitizeImageSrc(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (/^data:image\/(?:png|jpe?g|gif|webp);base64,[A-Za-z0-9+/=]+$/i.test(trimmed)) {
    return trimmed;
  }
  const lower = trimmed.toLowerCase();
  if (lower.startsWith("http://") || lower.startsWith("https://")) {
    try {
      const parsed = new URL(trimmed);
      if (parsed.protocol === "http:" || parsed.protocol === "https:") {
        return trimmed;
      }
      return null;
    } catch {
      return null;
    }
  }
  return null;
}

function parseImageBlock(line: string): { alt: string; src: string } | null {
  const match = /^!\[([^\]]*)\]\(([^)]+)\)[ \t]*$/.exec(line.trim());
  if (!match) return null;
  const safeSrc = sanitizeImageSrc(match[2]);
  if (!safeSrc) return null;
  return { alt: match[1].trim(), src: safeSrc };
}

/**
 * Only permit safe link schemes: http://, https://, mailto:, and fragment #.
 * Everything else (javascript:, data:, vbscript:, relative ambiguity, etc.)
 * is rejected and rendered as plain text.
 */
export function sanitizeLinkHref(raw: string): string | null {
  const trimmed = raw.trim();
  if (!trimmed) return null;
  if (trimmed.startsWith("#")) return trimmed;
  const lower = trimmed.toLowerCase();
  if (
    lower.startsWith("http://") ||
    lower.startsWith("https://") ||
    lower.startsWith("mailto:")
  ) {
    try {
      const parsed = new URL(trimmed);
      if (
        parsed.protocol === "http:" ||
        parsed.protocol === "https:" ||
        parsed.protocol === "mailto:"
      ) {
        return trimmed;
      }
      return null;
    } catch {
      return null;
    }
  }
  return null;
}

export function parseInline(input: string): InlineNode[] {
  const nodes: InlineNode[] = [];
  let buf = "";
  let i = 0;

  const flush = () => {
    if (buf) {
      nodes.push({ type: "text", text: buf });
      buf = "";
    }
  };

  while (i < input.length) {
    const ch = input[i];

    // Escaped character
    if (ch === "\\" && i + 1 < input.length) {
      buf += input[i + 1];
      i += 2;
      continue;
    }

    // Inline code span: `...`
    if (ch === "`") {
      const end = input.indexOf("`", i + 1);
      if (end !== -1) {
        flush();
        nodes.push({ type: "code", text: input.slice(i + 1, end) });
        i = end + 1;
        continue;
      }
    }

    // Link: [text](url)
    if (ch === "[") {
      const closeBracket = findMatchingBracket(input, i);
      if (closeBracket !== -1 && input[closeBracket + 1] === "(") {
        const closeParen = input.indexOf(")", closeBracket + 2);
        if (closeParen !== -1) {
          const label = input.slice(i + 1, closeBracket);
          const rawHref = input.slice(closeBracket + 2, closeParen);
          const safeHref = sanitizeLinkHref(rawHref);
          flush();
          if (safeHref) {
            nodes.push({
              type: "link",
              text: parseInline(label),
              href: safeHref,
            });
          } else {
            nodes.push({ type: "text", text: input.slice(i, closeParen + 1) });
          }
          i = closeParen + 1;
          continue;
        }
      }
    }

    // Bold: **...** or __...__
    if ((ch === "*" || ch === "_") && input[i + 1] === ch) {
      const marker = ch + ch;
      const end = input.indexOf(marker, i + 2);
      if (end !== -1 && end > i + 2) {
        flush();
        nodes.push({
          type: "bold",
          children: parseInline(input.slice(i + 2, end)),
        });
        i = end + 2;
        continue;
      }
    }

    // Italic: *...* or _..._
    if (ch === "*" || ch === "_") {
      const end = input.indexOf(ch, i + 1);
      if (end !== -1 && end > i + 1) {
        const prev = i > 0 ? input[i - 1] : " ";
        const nextAfter = end + 1 < input.length ? input[end + 1] : " ";
        const isUnderscoreWord =
          ch === "_" && /[A-Za-z0-9]/.test(prev) && /[A-Za-z0-9]/.test(nextAfter);
        if (!isUnderscoreWord) {
          flush();
          nodes.push({
            type: "italic",
            children: parseInline(input.slice(i + 1, end)),
          });
          i = end + 1;
          continue;
        }
      }
    }

    buf += ch;
    i += 1;
  }

  flush();
  return nodes;
}

function findMatchingBracket(input: string, openIndex: number): number {
  let depth = 0;
  for (let i = openIndex; i < input.length; i++) {
    if (input[i] === "\\") {
      i += 1;
      continue;
    }
    if (input[i] === "[") depth += 1;
    else if (input[i] === "]") {
      depth -= 1;
      if (depth === 0) return i;
    }
  }
  return -1;
}

function isHorizontalRule(line: string): boolean {
  const trimmed = line.trim();
  return /^(?:-[ \t]*){3,}$|^(?:\*[ \t]*){3,}$|^(?:_[ \t]*){3,}$/.test(trimmed);
}

function parseHeading(line: string): { level: 1 | 2 | 3 | 4 | 5 | 6; text: string } | null {
  const match = /^(#{1,6})[ \t]+(.+?)(?:[ \t]+#+)?$/.exec(line.trim());
  if (!match) return null;
  const level = match[1].length as 1 | 2 | 3 | 4 | 5 | 6;
  return { level, text: match[2].trim() };
}

function parseFenceOpen(line: string): { marker: "`" | "~"; count: number; lang: string } | null {
  const match = /^(`{3,}|~{3,})[ \t]*([^\s`~]*)/.exec(line.trimStart());
  if (!match) return null;
  return {
    marker: match[1][0] as "`" | "~",
    count: match[1].length,
    lang: match[2] || "",
  };
}

function isFenceClose(line: string, marker: "`" | "~", minCount: number): boolean {
  const trimmed = line.trim();
  if (trimmed.length < minCount) return false;
  for (let i = 0; i < trimmed.length; i++) {
    if (trimmed[i] !== marker) return false;
  }
  return true;
}

function parseUnorderedItem(line: string): { checked: boolean | null; text: string } | null {
  const match = /^[ \t]*[-*+][ \t]+(.*)$/.exec(line);
  if (!match) return null;
  const rest = match[1];
  const cb = /^\[([ xX])\](?:[ \t]+(.*)|$)/.exec(rest);
  if (cb) {
    return {
      checked: cb[1] === "x" || cb[1] === "X",
      text: (cb[2] ?? "").trim(),
    };
  }
  return { checked: null, text: rest };
}

function parseOrderedItem(line: string): { checked: boolean | null; text: string } | null {
  const match = /^[ \t]*\d+[.)][ \t]+(.*)$/.exec(line);
  if (!match) return null;
  const rest = match[1];
  const cb = /^\[([ xX])\](?:[ \t]+(.*)|$)/.exec(rest);
  if (cb) {
    return {
      checked: cb[1] === "x" || cb[1] === "X",
      text: (cb[2] ?? "").trim(),
    };
  }
  return { checked: null, text: rest };
}

function truncateQuote(text: string, maxLen = 180): string {
  const compact = text.replace(/\s+/g, " ").trim();
  if (compact.length <= maxLen) return compact;
  return compact.slice(0, maxLen - 1).trimEnd() + "…";
}

export function parseMarkdown(source: string): BlockNode[] {
  const lines = source.replace(/\r\n/g, "\n").split("\n");
  const blocks: BlockNode[] = [];
  let currentHeading: string | null = null;
  let i = 0;
  let blockSeq = 0;

  const nextId = (lineStart: number) => `b-${lineStart}-${++blockSeq}`;

  while (i < lines.length) {
    const line = lines[i];
    const lineNum = i + 1;

    // Skip blank lines
    if (line.trim() === "") {
      i += 1;
      continue;
    }

    // Fenced code block
    const fence = parseFenceOpen(line);
    if (fence) {
      const codeLines: string[] = [];
      i += 1;
      while (i < lines.length && !isFenceClose(lines[i], fence.marker, fence.count)) {
        codeLines.push(lines[i]);
        i += 1;
      }
      if (i < lines.length) i += 1; // consume closing fence
      const code = codeLines.join("\n");
      blocks.push({
        type: "code",
        id: nextId(lineNum),
        lineStart: lineNum,
        heading: currentHeading,
        lang: fence.lang,
        code,
        rawText: truncateQuote(code),
      });
      continue;
    }

    // Heading
    const heading = parseHeading(line);
    if (heading) {
      currentHeading = heading.text;
      blocks.push({
        type: "heading",
        id: nextId(lineNum),
        lineStart: lineNum,
        heading: heading.text,
        level: heading.level,
        children: parseInline(heading.text),
        rawText: truncateQuote(heading.text),
      });
      i += 1;
      continue;
    }

    // Horizontal rule
    if (isHorizontalRule(line)) {
      blocks.push({
        type: "hr",
        id: nextId(lineNum),
        lineStart: lineNum,
        heading: currentHeading,
        rawText: "---",
      });
      i += 1;
      continue;
    }

    // Standalone image block: ![alt](src)
    const img = parseImageBlock(line);
    if (img) {
      blocks.push({
        type: "image",
        id: nextId(lineNum),
        lineStart: lineNum,
        heading: currentHeading,
        alt: img.alt,
        src: img.src,
        rawText: img.alt || "Image",
      });
      i += 1;
      continue;
    }

    // Blockquote
    if (/^[ \t]*>/.test(line)) {
      const quoteLines: string[] = [];
      while (i < lines.length && /^[ \t]*>/.test(lines[i])) {
        quoteLines.push(lines[i].replace(/^[ \t]*>[ \t]?/, ""));
        i += 1;
      }
      const text = quoteLines.join("\n").trim();
      blocks.push({
        type: "blockquote",
        id: nextId(lineNum),
        lineStart: lineNum,
        heading: currentHeading,
        children: parseInline(text.replace(/\n+/g, " ")),
        rawText: truncateQuote(text),
      });
      continue;
    }

    // Unordered list
    const ulFirst = parseUnorderedItem(line);
    if (ulFirst) {
      const items: ListItemNode[] = [];
      while (i < lines.length) {
        const parsed = parseUnorderedItem(lines[i]);
        if (!parsed) break;
        items.push({
          checked: parsed.checked,
          children: parseInline(parsed.text),
          lineStart: i + 1,
          rawText: parsed.text,
        });
        i += 1;
      }
      blocks.push({
        type: "list",
        ordered: false,
        id: nextId(lineNum),
        lineStart: lineNum,
        heading: currentHeading,
        items,
        rawText: truncateQuote(items.map((it) => it.rawText).join("; ")),
      });
      continue;
    }

    // Ordered list
    const olFirst = parseOrderedItem(line);
    if (olFirst) {
      const items: ListItemNode[] = [];
      while (i < lines.length) {
        const parsed = parseOrderedItem(lines[i]);
        if (!parsed) break;
        items.push({
          checked: parsed.checked,
          children: parseInline(parsed.text),
          lineStart: i + 1,
          rawText: parsed.text,
        });
        i += 1;
      }
      blocks.push({
        type: "list",
        ordered: true,
        id: nextId(lineNum),
        lineStart: lineNum,
        heading: currentHeading,
        items,
        rawText: truncateQuote(items.map((it) => it.rawText).join("; ")),
      });
      continue;
    }

    // Paragraph (consume consecutive non-blank, non-block lines)
    const paraLines: string[] = [];
    while (i < lines.length) {
      const cur = lines[i];
      if (
        cur.trim() === "" ||
        parseFenceOpen(cur) ||
        parseHeading(cur) ||
        isHorizontalRule(cur) ||
        parseImageBlock(cur) ||
        /^[ \t]*>/.test(cur) ||
        parseUnorderedItem(cur) ||
        parseOrderedItem(cur)
      ) {
        break;
      }
      paraLines.push(cur);
      i += 1;
    }
    const text = paraLines.join(" ").trim();
    blocks.push({
      type: "paragraph",
      id: nextId(lineNum),
      lineStart: lineNum,
      heading: currentHeading,
      children: parseInline(text),
      rawText: truncateQuote(text),
    });
  }

  return blocks;
}
