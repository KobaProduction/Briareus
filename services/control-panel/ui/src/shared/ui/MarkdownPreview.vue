<script setup lang="ts">
import { computed } from "vue"
import { marked } from "marked"
import DOMPurify from "dompurify"
import hljs from "highlight.js/lib/core"
import javascript from "highlight.js/lib/languages/javascript"
import typescript from "highlight.js/lib/languages/typescript"
import json from "highlight.js/lib/languages/json"
import python from "highlight.js/lib/languages/python"
import rust from "highlight.js/lib/languages/rust"
import bash from "highlight.js/lib/languages/bash"
import yaml from "highlight.js/lib/languages/yaml"
import "highlight.js/styles/github-dark.css"

for (const [name, grammar] of Object.entries({ javascript, typescript, json, python, rust, bash, yaml })) hljs.registerLanguage(name, grammar)
const props = defineProps<{ source: string }>()
const renderer = new marked.Renderer()
const escapeHtml = (text: string) => text.replace(/&/g, "&amp;").replace(/</g, "&lt;").replace(/>/g, "&gt;")
renderer.code = ({ text, lang }) => {
  const language = (lang || "").split(/\s/)[0].toLowerCase()
  const safe = hljs.getLanguage(language) ? hljs.highlight(text, { language }).value : escapeHtml(text)
  return `<pre class="rounded-lg bg-[#0d1117] p-3 text-sm text-[#e6edf3] overflow-x-auto"><code class="hljs">${safe}</code></pre>`
}
const html = computed(() => DOMPurify.sanitize(marked.parse(props.source, { renderer, async: false, gfm: true, breaks: false }) as string, {
  USE_PROFILES: { html: true },
  FORBID_TAGS: ["style", "script", "iframe", "form", "input", "button", "svg", "math"],
  FORBID_ATTR: ["style", "srcset"],
}))
</script>
<template>
  <div class="markdown-preview min-h-40 min-w-0 break-words text-sm leading-7 text-foreground [&_a]:text-primary [&_a]:underline [&_blockquote]:border-l-2 [&_blockquote]:pl-3 [&_blockquote]:text-muted-foreground [&_code:not(.hljs)]:rounded [&_code:not(.hljs)]:bg-muted [&_code:not(.hljs)]:px-1 [&_h1]:mb-3 [&_h1]:text-xl [&_h1]:font-semibold [&_h2]:my-3 [&_h2]:text-lg [&_h2]:font-semibold [&_h3]:my-2 [&_h3]:font-semibold [&_hr]:my-4 [&_hr]:border-border [&_li]:ml-5 [&_li]:list-disc [&_ol_li]:list-decimal [&_p]:my-2 [&_pre]:my-3 [&_table]:block [&_table]:max-w-full [&_table]:overflow-x-auto [&_td]:border [&_td]:p-2 [&_th]:border [&_th]:p-2" v-html="html" />
</template>
