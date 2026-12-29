import type { ILink, ILinkHandler, Terminal } from '@xterm/xterm';
import { safeHttpUrl } from './urlSafety.ts';

export interface TerminalBufferLineLike {
  isWrapped: boolean;
  translateToString(trimRight?: boolean): string;
}

export interface TerminalBufferLike {
  length: number;
  getLine(y: number): TerminalBufferLineLike | undefined;
}

export interface DetectedTerminalLink {
  url: string;
  startX: number; // 1-based inclusive
  startY: number; // 1-based inclusive
  endX: number; // 1-based inclusive
  endY: number; // 1-based inclusive
}

const URL_START_RE = /https?:\/\/[^\s<>"')\]}>│┃]+/g;
const LEADING_URL_TOKEN_RE = /^[^\s<>"')\]}>│┃]+/;
const MAX_URL_WRAP_ROWS = 12;
const MAX_JOINED_URL_LEN = 4096;

const CONTINUATION_DISALLOWED_PREFIXES = new Set([
  '─',
  '━',
  '═',
  '╭',
  '╰',
  '┌',
  '└',
  '├',
  '❯',
  '›',
  '>',
  '●',
  '◯',
  '•',
  '○',
  '✻',
  '✳',
  '✽',
  '✢',
  '✓',
  '✔',
  '✗',
  '✕',
  '⎿',
  '↓',
  '↑',
  '⏵',
]);

interface RowSlice {
  text: string;
  startCol0: number; // 0-based inclusive column of text[0]
  endCol0: number; // 0-based exclusive column after text[text.length - 1]
}

/**
 * Strip optional outer TUI box border glyphs (`│` / `┃`) and inner padding while preserving exact
 * 0-based column coordinates for xterm.js `ILink.range`.
 */
function extractRowSlice(raw: string): RowSlice {
  let start = 0;
  let end = raw.length;

  while (end > start && (raw[end - 1] === ' ' || raw[end - 1] === '\t' || raw[end - 1] === '\u00a0')) {
    end -= 1;
  }
  while (start < end && (raw[start] === ' ' || raw[start] === '\t' || raw[start] === '\u00a0')) {
    start += 1;
  }

  // Strip a single outer vertical TUI box frame (`│ ... │` or `┃ ... ┃`) if present.
  if (start < end && (raw[start] === '│' || raw[start] === '┃')) {
    start += 1;
    while (start < end && (raw[start] === ' ' || raw[start] === '\t' || raw[start] === '\u00a0')) {
      start += 1;
    }
  }
  if (end > start && (raw[end - 1] === '│' || raw[end - 1] === '┃')) {
    end -= 1;
    while (end > start && (raw[end - 1] === ' ' || raw[end - 1] === '\t' || raw[end - 1] === '\u00a0')) {
      end -= 1;
    }
  }

  return {
    text: raw.slice(start, end),
    startCol0: start,
    endCol0: end,
  };
}

function isContinuationCandidateText(nextText: string): string | null {
  if (!nextText) return null;
  if (/^https?:\/\//i.test(nextText)) return null;
  const firstChar = nextText[0];
  if (CONTINUATION_DISALLOWED_PREFIXES.has(firstChar)) return null;
  const tokMatch = LEADING_URL_TOKEN_RE.exec(nextText);
  if (!tokMatch) return null;
  const tok = tokMatch[0];
  // Require the hard-wrapped continuation row to contain only the URL chunk (plus optional
  // closing sentence/paren punctuation at the very end of the URL), never prose words after spaces.
  const trailing = nextText.slice(tok.length);
  if (trailing.length > 0 && !/^[.,;:!?)\]}]+$/.test(trailing)) {
    return null;
  }
  return tok;
}

function shouldJoinHardWrappedContinuation(
  prevSegment: string,
  prevRowEndCol0: number,
  cols: number,
  nextToken: string
): boolean {
  const prevLast = prevSegment[prevSegment.length - 1] ?? '';
  const prevEndedWithJoinChar = /[&=%\-_/+?#:~.]/.test(prevLast);
  const nextHasUrlSyntax = /[=&%/+~_]/.test(nextToken) || /^[&=%/\-_]/.test(nextToken);
  const nearWrapMargin =
    prevRowEndCol0 >= Math.max(40, Math.floor(Math.max(1, cols) * 0.65)) ||
    prevSegment.length >= 48;

  if (prevEndedWithJoinChar) return true;
  if (nextHasUrlSyntax) return true;
  if (nearWrapMargin && /^[A-Za-z0-9\-._~%!$&'()*+,;=:@/?#]+$/.test(nextToken)) {
    // Reject standalone capitalized English words with a trailing period like `Done.`
    if (/^[A-Z][a-z]+\.$/.test(nextToken)) return false;
    return true;
  }
  return false;
}

/**
 * Extract clickable HTTP/HTTPS URLs intersecting 1-based `bufferLineNumber`, seamlessly joining
 * both soft-wrapped (`line.isWrapped`) and hard-wrapped (Ink/React/tmux indented or boxed)
 * multi-line URLs such as Claude and Google OAuth sign-in links.
 */
export function extractTerminalLinksForLine(
  buf: TerminalBufferLike,
  bufferLineNumber: number,
  cols: number
): DetectedTerminalLink[] {
  const lineIdx = bufferLineNumber - 1;
  if (lineIdx < 0 || lineIdx >= buf.length) return [];

  const getSlice = (idx: number): RowSlice => {
    const line = buf.getLine(idx);
    if (!line) return { text: '', startCol0: 0, endCol0: 0 };
    return extractRowSlice(line.translateToString(false));
  };

  // Walk backwards from `lineIdx` to locate the earliest row where a wrapped URL intersecting
  // `bufferLineNumber` could have started.
  let scanStart = lineIdx;
  for (let steps = 0; steps < MAX_URL_WRAP_ROWS && scanStart > 0; steps++) {
    const curLine = buf.getLine(scanStart);
    if (!curLine) break;
    const curSlice = getSlice(scanStart);
    if (curLine.isWrapped) {
      scanStart -= 1;
      continue;
    }
    if (!curSlice.text) break;
    if (/https?:\/\//i.test(curSlice.text)) {
      // This row already starts a URL; stop unless it was soft-wrapped (handled above).
      break;
    }
    if (isContinuationCandidateText(curSlice.text) !== null) {
      const prevSlice = getSlice(scanStart - 1);
      if (!prevSlice.text) break;
      scanStart -= 1;
      continue;
    }
    break;
  }

  const results: DetectedTerminalLink[] = [];
  const seen = new Set<string>();

  for (let r = scanStart; r <= lineIdx; r++) {
    const rowSlice = getSlice(r);
    if (!rowSlice.text || !rowSlice.text.includes('://')) continue;

    URL_START_RE.lastIndex = 0;
    let match: RegExpExecArray | null;
    while ((match = URL_START_RE.exec(rowSlice.text)) !== null) {
      let urlBuf = match[0];
      const startY = r + 1;
      const startX = rowSlice.startCol0 + match.index + 1;
      let endY = r + 1;
      let endX = rowSlice.startCol0 + match.index + match[0].length;
      let prevSegment = match[0];
      let prevRowEndCol0 = rowSlice.endCol0;

      // Only attempt multi-line continuation if the URL reached the end of row `r`'s content.
      const reachedRowEnd = match.index + match[0].length === rowSlice.text.length;
      if (reachedRowEnd) {
        for (
          let next = r + 1;
          next < buf.length &&
          next <= r + MAX_URL_WRAP_ROWS &&
          urlBuf.length < MAX_JOINED_URL_LEN;
          next++
        ) {
          const nextLine = buf.getLine(next);
          if (!nextLine) break;
          const nextSlice = getSlice(next);
          if (!nextSlice.text) break;

          if (nextLine.isWrapped) {
            const tokMatch = LEADING_URL_TOKEN_RE.exec(nextSlice.text);
            if (!tokMatch) break;
            const tok = tokMatch[0];
            urlBuf += tok;
            endY = next + 1;
            endX = nextSlice.startCol0 + tok.length;
            prevSegment = tok;
            prevRowEndCol0 = nextSlice.endCol0;
            if (tok.length < nextSlice.text.length) break;
          } else {
            const tok = isContinuationCandidateText(nextSlice.text);
            if (
              !tok ||
              !shouldJoinHardWrappedContinuation(prevSegment, prevRowEndCol0, cols, tok)
            ) {
              break;
            }
            urlBuf += tok;
            endY = next + 1;
            endX = nextSlice.startCol0 + tok.length;
            prevSegment = tok;
            prevRowEndCol0 = nextSlice.endCol0;
            if (tok.length < nextSlice.text.length) break;
          }
        }
      }

      const trimmedUrl = urlBuf.replace(/[.,;:!?]+$/, '');
      const strippedTail = urlBuf.length - trimmedUrl.length;
      if (strippedTail > 0) {
        endX = Math.max(1, endX - strippedTail);
      }

      const safe = safeHttpUrl(trimmedUrl);
      if (!safe) continue;
      if (bufferLineNumber < startY || bufferLineNumber > endY) continue;

      const key = `${startY}:${startX}-${endY}:${endX}`;
      if (seen.has(key)) continue;
      seen.add(key);

      results.push({
        url: safe,
        startX,
        startY,
        endX,
        endY,
      });
    }
  }

  return results;
}

/**
 * Create an xterm.js OSC 8 `linkHandler` that routes clicks through the provided cross-platform
 * URL opener (Tauri native browser, Android auth browser, or web `window.open`).
 */
export function createTerminalLinkHandler(
  openUrl: (url: string) => void
): ILinkHandler {
  return {
    activate(_ev: MouseEvent, text: string) {
      const safe = safeHttpUrl(text);
      if (!safe) return;
      openUrl(safe);
    },
  };
}

/**
 * Register a multi-line HTTP/HTTPS link provider on an xterm.js `Terminal` instance.
 */
export function registerTerminalLinkProvider(
  term: Terminal,
  openUrl: (url: string) => void
): { dispose(): void } {
  return term.registerLinkProvider({
    provideLinks(bufferLineNumber: number, callback: (links: ILink[] | undefined) => void) {
      const detected = extractTerminalLinksForLine(
        term.buffer.active,
        bufferLineNumber,
        Math.max(1, term.cols)
      );
      if (detected.length === 0) {
        callback(undefined);
        return;
      }
      const links: ILink[] = detected.map((item) => ({
        range: {
          start: { x: item.startX, y: item.startY },
          end: { x: item.endX, y: item.endY },
        },
        text: item.url,
        decorations: {
          pointerCursor: true,
          underline: true,
        },
        activate(_ev: MouseEvent, text: string) {
          const safe = safeHttpUrl(text);
          if (!safe) return;
          openUrl(safe);
        },
      }));
      callback(links);
    },
  });
}
