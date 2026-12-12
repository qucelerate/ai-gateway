import { normalizeApiError, type NormalizedError } from './api';

export type SignInRecoveryResult =
  | { ok: true; error: null }
  | { ok: false; error: NormalizedError };

export async function recoverSignIn(start: () => Promise<void>): Promise<SignInRecoveryResult> {
  try {
    await start();
    return { ok: true, error: null };
  } catch (caught) {
    return { ok: false, error: normalizeApiError(caught) };
  }
}

/**
 * What a failed sign-in means, in words, for the codes the gateway's
 * sign-in routes answer with. The gateway sends the browser back to the
 * console with `?sign_in_error=<code>` instead of showing it raw JSON.
 */
const SIGN_IN_MESSAGES: Record<string, string> = {
  network_error: 'The sign-in service could not be reached. Check your connection and try again.',
  authorization_url_missing: 'The sign-in service returned an incomplete response. Try again or contact an operator.',
  preprovisioned_membership_required:
    'You signed in with your organization’s identity provider, but that account is not a member here yet. ' +
    'If you already sign in with a password, your organization’s owner needs to verify your email domain under Settings → Sign-in; ' +
    'otherwise ask an owner or admin to invite you.',
  enabled_membership_required: 'Your access to this organization is turned off. Ask an owner or admin to turn it back on.',
  invalid_or_replayed_state: 'That sign-in link expired or was already used. Start the sign-in again.',
  browser_binding_required: 'The sign-in was started in another browser or tab, or your cookies were cleared. Start the sign-in again in this browser.',
  invalid_transaction: 'That sign-in link expired or was already used. Start the sign-in again.',
  missing_authorization_code: 'The identity provider did not complete the sign-in. Start the sign-in again.',
  claim_validation_failed: 'The identity provider’s answer could not be verified. Start the sign-in again; if it keeps happening, contact an operator.',
  oidc_backend_rejected: 'The identity provider refused the sign-in. Check with your identity provider’s administrator, then try again.',
  oidc_backend_unavailable: 'Your identity provider could not be reached. Try again in a few minutes.',
  oidc_provider_unavailable: 'Your identity provider could not be reached. Try again in a few minutes.',
  oidc_configuration_invalid: 'Single sign-on is not configured correctly for this gateway. Contact an operator.',
  oidc_disabled: 'Single sign-on is not turned on for this gateway. Sign in with your email and password instead.',
  identity_provider_changed: 'Your organization changed its identity provider while you were signing in. Start the sign-in again.',
  invitation_invalid: 'This invitation is not valid: it expired, was revoked or was already used. Ask for a new one.',
  sso_required: 'Your organization requires single sign-on. Sign in through your organization’s identity provider.',
  organization_or_team_context_denied: 'You are not allowed into that organization. Ask an owner or admin for access.',
  provider_test_session_required: 'Test the identity provider from the console session that saved it.',
  auth_store_unavailable: 'The gateway could not complete the sign-in just now. Try again in a few minutes.',
  identity_store_unavailable: 'The gateway could not complete the sign-in just now. Try again in a few minutes.',
  security_audit_unavailable: 'The gateway could not complete the sign-in just now. Try again in a few minutes.',
  authentication_unavailable: 'The gateway could not complete the sign-in just now. Try again in a few minutes.',
};

export function signInRecoveryMessage(code: string) {
  return SIGN_IN_MESSAGES[code]
    ?? `Sign-in did not complete (${code}). Try again, or contact an operator if it keeps happening.`;
}

/**
 * The sign-in failure the gateway sent the browser back with, if any, and
 * the address without it, so a reload does not show it again.
 */
export function takeSignInError(href: string): { code: string; cleaned: string } | null {
  const url = new URL(href);
  const code = url.searchParams.get('sign_in_error');
  if (code === null) return null;
  url.searchParams.delete('sign_in_error');
  const safe = /^[a-z_]{1,64}$/.test(code) ? code : 'unknown_error';
  return { code: safe, cleaned: `${url.pathname}${url.search}${url.hash}` };
}
