import { describe, expect, it } from 'vitest';
import { recoverSignIn, signInRecoveryMessage, takeSignInError } from './sign-in-recovery';

describe('sign-in recovery', () => {
  it('turns a failed OIDC start into actionable recovery state', async () => {
    const result = await recoverSignIn(async () => { throw new Error('offline'); });
    expect(result).toEqual({ ok: false, error: { status: 0, code: 'network_error' } });
    if (result.ok) throw new Error('expected sign-in recovery to fail');
    expect(signInRecoveryMessage(result.error.code)).toContain('try again');
  });

  it('reports a successful start without an error', async () => {
    await expect(recoverSignIn(async () => undefined)).resolves.toEqual({ ok: true, error: null });
  });

  it('explains a sign-in the gateway sent back, in words', () => {
    const message = signInRecoveryMessage('preprovisioned_membership_required');
    expect(message).toContain('not a member here yet');
    expect(message).not.toContain('preprovisioned');
    expect(signInRecoveryMessage('something_new')).toContain('(something_new)');
  });

  it('takes the failure from the address and leaves the rest', () => {
    expect(takeSignInError('https://gw.example/admin/?sign_in_error=invitation_invalid&x=1#top'))
      .toEqual({ code: 'invitation_invalid', cleaned: '/admin/?x=1#top' });
    expect(takeSignInError('https://gw.example/admin/?sign_in_error=%3Cscript%3E'))
      .toEqual({ code: 'unknown_error', cleaned: '/admin/' });
    expect(takeSignInError('https://gw.example/admin/')).toBeNull();
  });
});
