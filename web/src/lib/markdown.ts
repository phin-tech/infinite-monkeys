// Extendable, XSS-safe CommonMark + GFM Markdown parser backed by mdast.
// Produces structured block/inline AST nodes only — never HTML strings.
// To add syntax (e.g. math, directives, frontmatter), register additional
// micromark / mdast-util extensions in `MICROMARK_EXTENSIONS` / `MDAST_EXTENSIONS`.

import { fromMarkdown } from "mdast-util-from-markdown";
import { gfmFromMarkdown } from "mdast-util-gfm";
import { gfm } from "micromark-extension-gfm";
import type {
  BlockContent,
  DefinitionContent,
  ListItem,
  PhrasingContent,
  RootContent,
  TableCell,
} from "mdast";

export type InlineNode =
  | { type: "text"; text: string }
  | { type: "code"; text: string }
  | { type: "bold"; children: InlineNode[] }
  | { type: "italic"; children: InlineNode[] }
  | { type: "strike"; children: InlineNode[] }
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
  lineEnd: number;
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
    })
  | (BlockMeta & {
      type: "table";
      headers: InlineNode[][];
      rows: InlineNode[][][];
    });

const MICROMARK_EXTENSIONS = [gfm()];
const MDAST_EXTENSIONS = [gfmFromMarkdown()];

/**
 * Only permit safe link schemes: http://, https://, mailto:, and fragment #.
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

function truncateQuote(text: string, maxLen = 180): string {
  const compact = text.replace(/\s+/g, " ").trim();
  if (compact.length <= maxLen) return compact;
  return compact.slice(0, maxLen - 1).trimEnd() + "…";
}

function plainText(nodes: InlineNode[]): string {
  return nodes
    .map((n) => {
      if (n.type === "text" || n.type === "code") return n.text;
      if (n.type === "link") return plainText(n.text);
      return plainText(n.children);
    })
    .join("");
}

function convertPhrasing(nodes: PhrasingContent[]): InlineNode[] {
  const out: InlineNode[] = [];
  for (const node of nodes) {
    switch (node.type) {
      case "text":
        out.push({ type: "text", text: node.value });
        break;
      case "inlineCode":
        out.push({ type: "code", text: node.value });
        break;
      case "strong":
        out.push({ type: "bold", children: convertPhrasing(node.children) });
        break;
      case "emphasis":
        out.push({ type: "italic", children: convertPhrasing(node.children) });
        break;
      case "delete":
        out.push({ type: "strike", children: convertPhrasing(node.children) });
        break;
      case "link": {
        const href = sanitizeLinkHref(node.url);
        const text = convertPhrasing(node.children);
        if (href) {
          out.push({ type: "link", text, href });
        } else {
          out.push(...text);
        }
        break;
      }
      case "image": {
        out.push({ type: "text", text: node.alt || node.url });
        break;
      }
      case "break":
        out.push({ type: "text", text: " " });
        break;
      case "html":
        // Never emit raw HTML; show escaped text only.
        out.push({ type: "text", text: node.value });
        break;
      default:
        break;
    }
  }
  return out;
}

function flattenBlockText(children: (BlockContent | DefinitionContent)[]): InlineNode[] {
  const out: InlineNode[] = [];
  children.forEach((child, idx) => {
    if (idx > 0) out.push({ type: "text", text: " " });
    if (child.type === "paragraph" || child.type === "heading") {
      out.push(...convertPhrasing(child.children));
    } else if (child.type === "blockquote") {
      out.push(...flattenBlockText(child.children));
    } else if (child.type === "code") {
      out.push({ type: "code", text: child.value });
    } else if (child.type === "list") {
      child.children.forEach((li, liIdx) => {
        if (liIdx > 0) out.push({ type: "text", text: "; " });
        out.push(...flattenBlockText(li.children));
      });
    }
  });
  return out;
}

function convertListItem(item: ListItem): ListItemNode {
  const children = flattenBlockText(item.children);
  return {
    checked: typeof item.checked === "boolean" ? item.checked : null,
    children,
    lineStart: item.position?.start.line ?? 1,
    rawText: truncateQuote(plainText(children)),
  };
}

function convertTableCell(cell: TableCell): InlineNode[] {
  return convertPhrasing(cell.children);
}

export function parseInline(input: string): InlineNode[] {
  const tree = fromMarkdown(input, {
    extensions: MICROMARK_EXTENSIONS,
    mdastExtensions: MDAST_EXTENSIONS,
  });
  const first = tree.children[0];
  if (first && first.type === "paragraph") {
    return convertPhrasing(first.children);
  }
  return input ? [{ type: "text", text: input }] : [];
}

export function parseMarkdown(source: string): BlockNode[] {
  const tree = fromMarkdown(source.replace(/\r\n/g, "\n"), {
    extensions: MICROMARK_EXTENSIONS,
    mdastExtensions: MDAST_EXTENSIONS,
  });

  const blocks: BlockNode[] = [];
  let currentHeading: string | null = null;
  let blockSeq = 0;

  const nextId = (lineStart: number) => `b-${lineStart}-${++blockSeq}`;

  for (const node of tree.children as RootContent[]) {
    const lineStart = node.position?.start.line ?? 1;
    const lineEnd = node.position?.end.line ?? lineStart;

    switch (node.type) {
      case "heading": {
        const children = convertPhrasing(node.children);
        const raw = truncateQuote(plainText(children));
        currentHeading = raw;
        blocks.push({
          type: "heading",
          id: nextId(lineStart),
          lineStart,
          lineEnd,
          heading: raw,
          level: node.depth,
          children,
          rawText: raw,
        });
        break;
      }
      case "paragraph": {
        // Standalone image paragraph -> render as dedicated image figure block.
        if (node.children.length === 1 && node.children[0].type === "image") {
          const img = node.children[0];
          const safeSrc = sanitizeImageSrc(img.url);
          if (safeSrc) {
            blocks.push({
              type: "image",
              id: nextId(lineStart),
              lineStart,
              lineEnd,
              heading: currentHeading,
              alt: (img.alt ?? "").trim(),
              src: safeSrc,
              rawText: img.alt || "Image",
            });
            break;
          }
        }
        const children = convertPhrasing(node.children);
        blocks.push({
          type: "paragraph",
          id: nextId(lineStart),
          lineStart,
          lineEnd,
          heading: currentHeading,
          children,
          rawText: truncateQuote(plainText(children)),
        });
        break;
      }
      case "code": {
        blocks.push({
          type: "code",
          id: nextId(lineStart),
          lineStart,
          lineEnd,
          heading: currentHeading,
          lang: node.lang ?? "",
          code: node.value,
          rawText: truncateQuote(node.value),
        });
        break;
      }
      case "blockquote": {
        const children = flattenBlockText(node.children);
        blocks.push({
          type: "blockquote",
          id: nextId(lineStart),
          lineStart,
          lineEnd,
          heading: currentHeading,
          children,
          rawText: truncateQuote(plainText(children)),
        });
        break;
      }
      case "thematicBreak": {
        blocks.push({
          type: "hr",
          id: nextId(lineStart),
          lineStart,
          lineEnd,
          heading: currentHeading,
          rawText: "---",
        });
        break;
      }
      case "list": {
        const items = node.children.map(convertListItem);
        blocks.push({
          type: "list",
          ordered: Boolean(node.ordered),
          id: nextId(lineStart),
          lineStart,
          lineEnd,
          heading: currentHeading,
          items,
          rawText: truncateQuote(items.map((it) => it.rawText).join("; ")),
        });
        break;
      }
      case "table": {
        const [headerRow, ...bodyRows] = node.children;
        const headers = headerRow ? headerRow.children.map(convertTableCell) : [];
        const rows = bodyRows.map((row) =>
          headers.map((_, colIdx) =>
            row.children[colIdx] ? convertTableCell(row.children[colIdx]) : [],
          ),
        );
        blocks.push({
          type: "table",
          id: nextId(lineStart),
          lineStart,
          lineEnd,
          heading: currentHeading,
          headers,
          rows,
          rawText: truncateQuote(headers.map((h) => plainText(h)).join(" | ")),
        });
        break;
      }
      case "html": {
        // Never emit raw HTML; display safely as plain text paragraph.
        blocks.push({
          type: "paragraph",
          id: nextId(lineStart),
          lineStart,
          lineEnd,
          heading: currentHeading,
          children: [{ type: "text", text: node.value }],
          rawText: truncateQuote(node.value),
        });
        break;
      }
      default:
        break;
    }
  }

  return blocks;
}
