// Whether to offer create, edit and delete controls. A convenience only: the
// server checks every request, and a refused one shows its 403.

/** Membership roles whose admin role can read but not write: auditors,
 * read-only members, and members (who get the read-only admin role). */
const readOnlyRoles = new Set(['auditor', 'readonly', 'read-only', 'read_only', 'member', 'read_only_member']);

/** False only for a role known to be read-only; an unknown or missing role
 * keeps the controls and lets the server decide. */
export function offersChanges(role: string | null | undefined): boolean {
  return !role || !readOnlyRoles.has(role.toLowerCase());
}

/** Roles, membership or admin, that hold `budget_write` (owners and admins);
 * the rest of the known roles do not. */
const budgetWriters = new Set(['owner', 'admin', 'organization_owner', 'organization_admin']);
const knownRoles = new Set([...readOnlyRoles, ...budgetWriters, 'operator', 'team_admin']);

/** Whether to offer changes guarded by `budget_write`, such as budgets and
 * model access (D-056); an unknown or missing role keeps them. */
export function offersBudgetChanges(role: string | null | undefined): boolean {
  if (!role) return true;
  const known = role.toLowerCase();
  return budgetWriters.has(known) || !knownRoles.has(known);
}
