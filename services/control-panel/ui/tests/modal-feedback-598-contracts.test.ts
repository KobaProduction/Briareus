import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { parse } from "@vue/compiler-sfc"

function sfc(path: string): { script: string; template: string } {
  const file = fileURLToPath(new URL("../src/" + path, import.meta.url))
  const parsed = parse(readFileSync(file, "utf8").replace(/\r\n/g, "\n"), { filename: file })
  expect(parsed.errors).toEqual([])
  return { script: parsed.descriptor.scriptSetup?.content ?? "", template: parsed.descriptor.template?.content ?? "" }
}

describe("Control Panel shared modal mutation/error contracts (#598)", () => {
  test("Dialog uses existing Reka focus semantics and prevents dismiss while a mutation is pending", () => {
    const { script, template } = sfc("shared/ui/dialog/DialogContent.vue")
    expect(script).toContain("busy?: boolean")
    expect(script).toContain("if (props.busy) event.preventDefault()")
    expect(template).toContain('@escape-key-down="preventDismissWhileBusy"')
    expect(template).toContain('@interact-outside="preventDismissWhileBusy"')
    expect(template).toContain(':aria-busy="busy || undefined"')
    expect(template).toContain(':disabled="busy"')
    expect(template).toContain("@close-auto-focus=\"restoreFocus\"")
    expect(template).toContain('@open-auto-focus="rememberFocus"')
  })

  test("provider-account editor announces save failures inside its dialog and preserves draft while saving", () => {
    const { script, template } = sfc("features/accounts/AccountsPanel.vue")
    expect(script).toContain('const saveError = ref("")')
    expect(script).toContain('saveError.value = caught instanceof Error')
    expect(script).not.toContain('error.value = caught instanceof Error ? caught.message : "Unable to save account"')
    expect(script).toContain("if (saving.value) return")
    expect(script).toContain("const editorBusy = computed(() => saving.value || policySaving.value)")
    expect(script).toContain("const connectionLocked = computed(() => policyDirty.value || policySaving.value)")
    expect(script).toContain("!modalOpen.value || editorBusy.value || connectionLocked.value || !dirty.value")
    const firstModal = template.slice(template.indexOf('<Dialog :open="modalOpen"'), template.indexOf("</Dialog>"))
    expect(firstModal).toContain(':busy="saving"')
    expect(firstModal).toContain('<fieldset class="min-w-0" :disabled="saving">')
    expect(firstModal).toContain('v-if="saveError" role="alert"')
    expect(firstModal).toContain(':disabled="saving" @click="resetDraft"')
    expect(firstModal).toContain(':disabled="saving || credentialReading')
  })

  test("Skills Manager connects GitHub libraries with guarded error feedback and no skill editor", () => {
    const { script, template } = sfc("pages/services/knowledge/skills-manager/SkillsManagerPage.vue")
    const start = template.indexOf('<Dialog :open="createOpen"')
    expect(start).toBeGreaterThan(-1)
    const modal = template.slice(start, template.indexOf("</Dialog>", start))
    expect(modal).toContain(':busy="m.busy"')
    expect(modal).toContain('v-if="m.error" role="alert"')
    expect(modal).toContain('v-if="m.refreshRequired"')
    expect(modal).toContain(':disabled="m.busy"')
    expect(modal).toContain('@submit.prevent="submitSource"')
    expect(script).toContain('if (await m.createGithub(spec))')
    expect(template).not.toContain('createSkillOpen')
    expect(template).not.toContain('SkillPackagePreview')
  })
})
