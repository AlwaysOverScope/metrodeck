/**
 * Split trailing non-URL punctuation, HTML entities, unbalanced closing delimiters,
 * and Markdown emphasis markers (`*`, `~`, `_`) off a matched bare `http(s)://` URL
 * so autolinking never swallows closing bold/italic/strikethrough delimiters like
 * `**http://192.168.50.95:8477**` into the clickable `href`.
 */
export function splitAutolinkUrl(rawMatch: string): { url: string; trailing: string } {
  let url = rawMatch;
  let trailing = '';

  while (url.length > 0) {
    const entityMatch = url.match(/(&quot;|&lt;|&gt;|&#39;|&apos;)$/);
    if (entityMatch) {
      trailing = entityMatch[1] + trailing;
      url = url.slice(0, -entityMatch[1].length);
      continue;
    }

    const lastCh = url[url.length - 1];
    if (/[.,;:!?)}\*~_]/.test(lastCh)) {
      if (lastCh === ')') {
        const opens = (url.match(/\(/g) || []).length;
        const closes = (url.match(/\)/g) || []).length;
        if (opens >= closes) break;
      } else if (lastCh === '}') {
        const opens = (url.match(/\{/g) || []).length;
        const closes = (url.match(/\}/g) || []).length;
        if (opens >= closes) break;
      }
      trailing = lastCh + trailing;
      url = url.slice(0, -1);
      continue;
    }
    break;
  }

  return { url, trailing };
}
