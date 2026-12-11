/**
 * Remembering which tab each project was left on.
 *
 * Switching projects used to keep whatever tab was open, so picking Notes for one project meant
 * every project opened on Notes. Each project now returns to where you left it.
 *
 * The areas come from the router's own `meta.area`, so this module holds only the policy — which
 * areas belong to a project — and never a second copy of the route table.
 */

/**
 * Areas that are part of a project's workspace, and so worth remembering per project.
 *
 * `config` is deliberately absent: Settings, Integrations, Updates and friends are not about any
 * one project, and being thrown out of them by switching project would trade one jarring
 * behaviour for another. `dashboard` is absent for the same reason — it is the fleet view across
 * every project.
 */
export const PROJECT_SCOPED_AREAS: readonly string[] = ['work', 'specflow'];

export function isProjectScopedArea(area: unknown): boolean {
  return typeof area === 'string' && PROJECT_SCOPED_AREAS.includes(area);
}

export interface ProjectSwitchNavigation {
  /** Whether the tab currently open belongs to a project. */
  currentIsProjectScoped: boolean;
  /** Path currently open. */
  currentPath: string;
  /** Path this project was last left on, if any. */
  rememberedPath?: string | null;
}

/**
 * Where to go when the active project changes, or `null` to stay put.
 *
 * Staying put is the answer whenever there is no better one, because it is what the app did
 * before: a project with no memory yet, or a switch made from Settings, should not move you.
 */
export function nextPathForProjectSwitch({
  currentIsProjectScoped,
  currentPath,
  rememberedPath,
}: ProjectSwitchNavigation): string | null {
  // Switching project while in Settings is not a request to leave Settings.
  if (!currentIsProjectScoped) return null;

  const remembered = (rememberedPath ?? '').trim();
  if (!remembered) return null;

  // Already there — navigating would be a redundant router push.
  if (remembered === currentPath) return null;

  return remembered;
}

/**
 * Whether this route is worth recording against the active project.
 *
 * Only project-scoped areas, so Settings can never become a project's remembered tab and then be
 * restored on a later switch.
 */
export function shouldRememberPathForProject(opts: {
  area: unknown;
  path: string;
  projectId: string | null | undefined;
}): boolean {
  if (!opts.projectId) return false;
  if (!opts.path.trim()) return false;
  return isProjectScopedArea(opts.area);
}
