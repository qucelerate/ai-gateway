import { describe, expect, it } from 'vitest';
import { offersBudgetChanges, offersChanges } from './write-access';

describe('offersChanges', () => {
  it('hides changes from roles that can only read', () => {
    for (const role of ['Auditor', 'ReadOnly', 'Member', 'read-only', 'read_only_member']) expect(offersChanges(role)).toBe(false);
  });

  it('offers changes to owners and admins, and leaves an unknown role to the server', () => {
    for (const role of ['Owner', 'Admin', 'organization_admin', null, undefined, '']) expect(offersChanges(role)).toBe(true);
  });
});

describe('offersBudgetChanges', () => {
  it('offers budget and model access changes to owners and admins only', () => {
    for (const role of ['Owner', 'Admin', 'organization_owner', 'organization_admin']) expect(offersBudgetChanges(role)).toBe(true);
    for (const role of ['Member', 'Auditor', 'ReadOnly', 'operator', 'team_admin', 'read_only_member']) expect(offersBudgetChanges(role)).toBe(false);
  });

  it('leaves an unknown or missing role to the server', () => {
    for (const role of ['steward', null, undefined, '']) expect(offersBudgetChanges(role)).toBe(true);
  });
});
