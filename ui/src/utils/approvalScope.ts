import { formatKind, type ApprovalItem, type ApprovalKind } from '../types/protocol.ts';

export type InboxKindFilter =
  | 'all'
  | 'user_question'
  | 'suggestion'
  | 'access_ext'
  | 'code_review';

export interface ApprovalScopeLike {
  id: string;
  status: string;
  kind?: ApprovalKind | string;
  project_id?: string | null;
}

/**
 * Approvals that represent machine/fleet-wide operator permissions or unscoped global asks
 * stay visible in Inbox and Inbox badges regardless of which project tab is currently selected.
 *
 * `compute_access` approvals (e.g. "Isolated Build on <Machine>") record the requesting session's
 * `project_id`, but ask for permission to use one of the operator's own machines; hiding them when
 * another project is active strands builds waiting on the operator.
 */
export function isAlwaysVisibleApproval(item: ApprovalScopeLike): boolean {
  if (!item.project_id) return true;
  if (item.kind !== undefined && formatKind(item.kind as ApprovalKind) === 'compute_access') {
    return true;
  }
  return false;
}

/**
 * Shared project-scope filter used by BOTH `app.activeProjectPendingApprovals` (badges) and
 * `ApprovalsView` (list + tab count) so badge counts and Inbox items always agree.
 */
export function matchesApprovalProjectScope(
  item: ApprovalScopeLike,
  activeProjectId: string | null | undefined,
  scopeAll = false
): boolean {
  if (scopeAll || !activeProjectId) return true;
  if (isAlwaysVisibleApproval(item)) return true;
  return item.project_id === activeProjectId;
}

/**
 * Count pending approvals currently hidden in other projects while viewing a single project.
 */
export function countOtherProjectsPendingApprovals(
  approvals: ApprovalScopeLike[],
  activeProjectId: string | null | undefined,
  scopeAll = false
): number {
  if (scopeAll || !activeProjectId) return 0;
  return approvals.filter(
    (a) => a.status === 'pending' && !matchesApprovalProjectScope(a, activeProjectId, false)
  ).length;
}

/**
 * Category filter for Inbox tabs (`All`, `Questions`, `Suggestions`, `Access & Extensions`,
 * `Code Reviews`). Includes `compute_access` under `Access & Extensions`.
 */
export function matchesInboxKindFilter(
  item: Pick<ApprovalItem, 'kind'>,
  filter: InboxKindFilter
): boolean {
  if (filter === 'all') return true;
  const k = formatKind(item.kind);
  if (filter === 'user_question') return k === 'user_question';
  if (filter === 'suggestion') return k === 'suggestion';
  if (filter === 'code_review') return k === 'code_review';
  if (filter === 'access_ext') {
    return (
      k === 'compute_access' ||
      k === 'access_request' ||
      k === 'extension_install' ||
      k === 'lock_ai_permission' ||
      k === 'lock_ai_feature_or_tool' ||
      k === 'tool_permission_grant'
    );
  }
  return true;
}
