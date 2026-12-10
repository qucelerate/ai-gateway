<script setup lang="ts">
// The cookie choice on the public documentation site (analytics.mjs): shown
// until the visitor accepts or rejects, and only on that host, so copies of
// these docs served anywhere else never show it.
import { onMounted, ref } from 'vue'
import { analyticsHost, setConsent, storedConsent } from './analytics.mjs'

const open = ref(false)

onMounted(() => {
  if (!analyticsHost(location.hostname)) return
  let choice = null
  try {
    choice = storedConsent(localStorage)
  } catch {
    // localStorage unavailable: ask.
  }
  open.value = choice === null
})

function choose(granted: boolean) {
  setConsent(granted)
  open.value = false
}
</script>

<template>
  <div v-if="open" class="consent" role="dialog" aria-labelledby="consent-title" aria-describedby="consent-description">
    <div class="consent-text">
      <p id="consent-title" class="consent-title">Cookie settings</p>
      <p id="consent-description">
        We use cookies to see how these docs are used and improve them. You can accept or reject them; the docs work the same either way.
      </p>
    </div>
    <div class="consent-actions">
      <button type="button" class="consent-button" @click="choose(false)">Reject all</button>
      <button type="button" class="consent-button consent-accept" @click="choose(true)">Accept all</button>
    </div>
  </div>
</template>

<style scoped>
.consent {
  position: fixed;
  right: 16px;
  bottom: 16px;
  left: 16px;
  z-index: 100;
  display: flex;
  flex-wrap: wrap;
  align-items: center;
  justify-content: space-between;
  gap: 12px 24px;
  max-width: 960px;
  margin: 0 auto;
  padding: 16px 20px;
  border: 1px solid var(--vp-c-divider);
  border-radius: 8px;
  background-color: var(--vp-c-bg);
  box-shadow: var(--vp-shadow-3);
  font-size: 0.875rem;
  color: var(--vp-c-text-1);
}

.consent-text {
  flex: 1 1 320px;
}

.consent-text p {
  margin: 0;
  line-height: 1.5;
}

.consent-title {
  font-weight: 600;
  margin-bottom: 4px !important;
}

.consent-actions {
  display: flex;
  gap: 8px;
}

.consent-button {
  border: 1px solid var(--vp-c-divider);
  border-radius: 6px;
  padding: 6px 14px;
  background-color: var(--vp-c-bg-alt);
  color: var(--vp-c-text-1);
  font-weight: 500;
  cursor: pointer;
}

.consent-button:hover {
  border-color: var(--vp-c-brand-1);
}

.consent-accept {
  border-color: var(--vp-c-brand-1);
  background-color: var(--vp-c-brand-1);
  /* The page background as text: white on the light theme's dark blue,
     near-black on the dark theme's light blue, as the company bar's
     Contact button has. */
  color: var(--vp-c-bg);
}

.consent-accept:hover {
  border-color: var(--vp-c-brand-2);
  background-color: var(--vp-c-brand-2);
}
</style>
