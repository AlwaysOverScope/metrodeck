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
  const isRawJsonUrl =
    isHttp &&
    (lower.endsWith('.json') ||
      lower.includes('/raw/') ||
      lower.includes('raw.githubusercontent.com'));
  const isGitUrl =
    lower.startsWith('ssh://') ||
    lower.startsWith('git@') ||
    (isHttp && !isRawJsonUrl);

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
