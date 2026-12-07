// The theme choice these docs share with https://qucelerate.com: a cookie,
// `qc_theme` (`light` or `dark`; none means follow the system), on the
// registrable domain, so choosing on either site sets both. The website
// reads and writes the same cookie (its src/layouts/Layout.astro).

export const COMPANY_SITE = 'https://qucelerate.com'
export const THEME_COOKIE = 'qc_theme'

/** The cookie's Domain attribute for this host: its last two labels
 * (qucelerate.com), or none on localhost and bare addresses. */
export function cookieDomain(host: string): string {
  if (!host.includes('.') || /^[\d.]+$/.test(host) || host.includes(':')) return ''
  return `; Domain=${host.split('.').slice(-2).join('.')}`
}

export function rememberTheme(theme: 'light' | 'dark'): void {
  const secure = location.protocol === 'https:' ? '; Secure' : ''
  document.cookie = `${THEME_COOKIE}=${theme}; Path=/; Max-Age=31536000; SameSite=Lax${cookieDomain(location.hostname)}${secure}`
}

/** Runs in <head> before the first paint (config.mts inlines it): the
 * cookie's choice becomes VitePress's stored appearance, so its own script
 * and its toggle state agree, and the class is set at once. No cookie: the
 * system decides (VitePress's `auto`). */
export const APPLY_THEME_SCRIPT = `(() => {
  try {
    const m = document.cookie.match(/(?:^|; )${THEME_COOKIE}=(light|dark)/);
    const choice = m ? m[1] : 'auto';
    localStorage.setItem('vitepress-theme-appearance', choice);
    const dark = choice === 'dark' || (choice === 'auto' && matchMedia('(prefers-color-scheme: dark)').matches);
    document.documentElement.classList.toggle('dark', dark);
  } catch (e) {}
})();`
