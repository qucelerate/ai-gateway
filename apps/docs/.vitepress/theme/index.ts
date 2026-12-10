import { h } from 'vue'
import DefaultTheme from 'vitepress/theme'
import CompanyBar from './CompanyBar.vue'
import ConsentBanner from './ConsentBanner.vue'
import MarkdownActions from './MarkdownActions.vue'
import './custom.css'

export default {
  extends: DefaultTheme,
  // Above everything: the company bar shared with qucelerate.com. Above each
  // doc page's content: copy or open its Markdown copy. Below everything:
  // the cookie choice, on the public site only (analytics.mjs).
  Layout: () => h(DefaultTheme.Layout, null, {
    'layout-top': () => h(CompanyBar),
    'doc-before': () => h(MarkdownActions),
    'layout-bottom': () => h(ConsentBanner)
  })
}
