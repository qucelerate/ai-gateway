// Analytics for the public documentation site only: Google Tag Manager,
// behind the same consent choice as https://qucelerate.com (its
// src/layouts/Layout.astro and ConsentBanner.astro). Every other copy of
// these docs, such as the docs image a deployment runs or `npm run dev`,
// measures nothing and shows no banner: the script below does nothing on
// any host but ANALYTICS_HOST.
//
// Consent Mode v2, advanced: everything is denied until the visitor
// accepts in the banner (ConsentBanner.vue); the choice is kept in
// localStorage under CONSENT_KEY, in the website's format.

export const ANALYTICS_HOST = 'gateway.qucelerate.com'
export const GTM_CONTAINER = 'GTM-MQ8X9FHL'
export const CONSENT_KEY = 'qc_consent'

/** True on the public documentation site, where analytics may run. */
export function analyticsHost(host) {
  return host === ANALYTICS_HOST
}

/** The visitor's stored choice: true, false, or null if none. */
export function storedConsent(storage) {
  try {
    const stored = JSON.parse(storage.getItem(CONSENT_KEY) ?? 'null')
    return typeof stored?.granted === 'boolean' ? stored.granted : null
  } catch {
    return null
  }
}

const CONSENT_TYPES = ['ad_storage', 'ad_user_data', 'ad_personalization', 'analytics_storage', 'personalization_storage', 'functionality_storage']

/** Records the visitor's choice and tells Google Tag Manager. */
export function setConsent(granted) {
  try {
    localStorage.setItem(CONSENT_KEY, JSON.stringify({ granted, timestamp: Date.now() }))
  } catch {
    // localStorage unavailable: the choice lasts for this page only.
  }
  const state = granted ? 'granted' : 'denied'
  if (typeof window.gtag === 'function') {
    window.gtag('consent', 'update', Object.fromEntries(CONSENT_TYPES.map((t) => [t, state])))
  }
}

/** Runs in <head> before the app (config.mts inlines it): on the public
 * site only, sets the denied defaults, applies a stored choice, and loads
 * the Tag Manager container. gtag is a global because the banner calls it. */
export const ANALYTICS_SCRIPT = `(() => {
  if (location.hostname !== ${JSON.stringify(ANALYTICS_HOST)}) return;
  window.dataLayer = window.dataLayer || [];
  window.gtag = function gtag() { window.dataLayer.push(arguments); };
  const denied = {${CONSENT_TYPES.map((t) => `${t}: 'denied'`).join(', ')}, security_storage: 'granted', wait_for_update: 500};
  gtag('consent', 'default', denied);
  try {
    const stored = JSON.parse(localStorage.getItem(${JSON.stringify(CONSENT_KEY)}) || 'null');
    if (stored && stored.granted === true) {
      gtag('consent', 'update', {${CONSENT_TYPES.map((t) => `${t}: 'granted'`).join(', ')}});
    }
  } catch (e) {}
  window.dataLayer.push({'gtm.start': Date.now(), event: 'gtm.js'});
  const script = document.createElement('script');
  script.async = true;
  script.src = 'https://www.googletagmanager.com/gtm.js?id=${GTM_CONTAINER}';
  document.head.appendChild(script);
})();`
