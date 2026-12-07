<script setup lang="ts">
// The company bar above the docs navbar: the same first tier as every page
// of https://qucelerate.com (logo, Products, the theme toggle, Contact), so
// the website and these docs read as one site. The navbar below it is the
// AI Gateway tier: its title leads to the product page, its items are the
// docs. Keep the links in step with the website's src/components/Nav.astro.
import { useData } from 'vitepress'
import { COMPANY_SITE, rememberTheme } from './site-theme'

const { isDark } = useData()

function toggle() {
  isDark.value = !isDark.value
  rememberTheme(isDark.value ? 'dark' : 'light')
}
</script>

<template>
  <header class="company-bar">
    <nav aria-label="QuCelerate" class="company-bar-inner">
      <a :href="`${COMPANY_SITE}/`" class="company-logo">
        <img src="/images/qucelerate-logo.png" alt="QuCelerate home" width="420" height="91" class="logo-light" />
        <img src="/images/qucelerate-logo-dark.png" alt="QuCelerate home" width="420" height="91" class="logo-dark" />
      </a>
      <ul class="company-links">
        <li><a :href="`${COMPANY_SITE}/#products`" class="company-link current">Products</a></li>
        <li>
          <button
            type="button"
            class="theme-toggle"
            :aria-label="isDark ? 'Switch to light theme' : 'Switch to dark theme'"
            :title="isDark ? 'Switch to light theme' : 'Switch to dark theme'"
            @click="toggle"
          >
            <svg v-if="isDark" viewBox="0 0 24 24" aria-hidden="true"><circle cx="12" cy="12" r="4.5" /><path d="M12 1.5v3M12 19.5v3M1.5 12h3M19.5 12h3M4.6 4.6l2.1 2.1M17.3 17.3l2.1 2.1M4.6 19.4l2.1-2.1M17.3 6.7l2.1-2.1" /></svg>
            <svg v-else viewBox="0 0 24 24" aria-hidden="true"><path d="M20.5 14.6A8.5 8.5 0 0 1 9.4 3.5a8.5 8.5 0 1 0 11.1 11.1Z" /></svg>
          </button>
        </li>
        <li><a :href="`${COMPANY_SITE}/#contact`" class="company-contact">Contact</a></li>
      </ul>
    </nav>
  </header>
</template>
