import type { PreviewExtensionSourceRequest } from '../types/protocol.ts';

export interface ExternalExtensionSourceOptions {
  gitRef?: string;
  manifestSubpath?: string;
}

/**
 * Classify user input in the "+ Custom Extension" -> "Git Repo / Manifest" installer into
 * either a remote manifest JSON URL, a Git repository URL (HTTPS/SSH), or a local filesystem
 * folder / manifest path.
 */
export function classifyExternalExtensionSource(
  raw: string,
  opts: ExternalExtensionSourceOptions = {}
): PreviewExtensionSourceRequest {
  const clean = raw.trim();
  const gitRef = opts.gitRef?.trim() || undefined;
  const manifestSubpath = opts.manifestSubpath?.trim() || undefined;
  const lower = clean.toLowerCase();
  const isHttp = lower.startsWith('http://') || lower.startsWith('https://');
  const isSshGit = lower.startsWith('ssh://') || lower.startsWith('git@');

  // Reject explicit URI schemes other than http(s):// and ssh:// (e.g. file://, javascript:, data:, ftp://)
  // while preserving single-letter Windows drive paths such as C:\path\to\extension.
  const schemeMatch = clean.match(/^([a-zA-Z][a-zA-Z0-9+.-]+):/);
  if (schemeMatch && !isHttp && !isSshGit) {
    throw new Error(
      `Unsupported extension source URI scheme "${schemeMatch[1]}:" — use https://, http://, ssh://, git@, or a local filesystem path.`
    );
  }
  if (isHttp) {
    try {
      const parsed = new URL(clean);
      if (parsed.protocol !== 'http:' && parsed.protocol !== 'https:') {
        throw new Error(`Unsupported protocol ${parsed.protocol}`);
      }
    } catch {
      throw new Error(`Invalid extension source URL: "${clean}"`);
    }
  }

  const isRawJsonUrl =
    isHttp &&
    (lower.endsWith('.json') ||
      lower.includes('/raw/') ||
      lower.includes('raw.githubusercontent.com'));
  const isGitUrl = isSshGit || (isHttp && !isRawJsonUrl);

  if (isRawJsonUrl) {
    return { manifest_url: clean };
  }
  if (isGitUrl) {
    return {
      git_repo_url: clean,
      git_ref: gitRef,
      manifest_subpath: manifestSubpath,
    };
  }
  return {
    local_manifest_path: clean,
    manifest_subpath: manifestSubpath,
  };
}
