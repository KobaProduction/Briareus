import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { parse } from "@vue/compiler-sfc"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"
const source = readFileSync(fileURLToPath(new URL("../src/pages/services/infrastructure/server/ServerFilesPage.vue", import.meta.url)), "utf8")

describe("Server Files concurrent navigation and recoverable writes (#598)", () => {
  test("folder navigation takes precedence over obsolete requests and locale updates columns", () => {
    expect(parse(source).errors).toEqual([])
    const header = readFileSync(fileURLToPath(new URL('../src/shared/ui/PageHeader.vue', import.meta.url)), 'utf8')
    expect(header).toContain('flex min-w-0 flex-wrap items-center gap-2')
    expect(source).toContain("let listingRevision = 0")
    expect(source).toContain("const revision = ++listingRevision")
    expect(source).toContain("if (revision !== listingRevision) return")
    expect(source).toContain("if (revision === listingRevision) loading.value = false")
    expect(source).toContain("const columns = computed<DataTableColumn[]>(() => [")
    expect(source).toContain("row-key=\"path\"")
    expect(source).toContain(':scroll-y="600"')
  })
  test("failed upload and mkdir stay in modal with announced errors and cannot repeat pending write", () => {
    expect(source).toContain("if (!uploadFile.value || mutationBusy.value) return")
    expect(source).toContain("if (!name || mutationBusy.value) return")
    expect(source).toContain('v-if="uploadError" role="alert"')
    expect(source).toContain('v-if="mkdirError" role="alert"')
    expect(source).toContain(':busy="uploadBusy"')
    expect(source).toContain(':busy="mkdirBusy"')
    expect(source).toContain('@update:open="($event) => { if (!$event && !(uploadBusy)) closeUpload() }"')
    expect(source).toContain('@update:open="($event) => { if (!$event && !(mkdirBusy)) closeMkdir() }"')
    expect(source).toContain(':open="uploadOpen"')
    expect(source).toContain(':open="mkdirOpen"')
    expect(source).not.toContain('v-model:open="uploadOpen"')
  })
  test("RU/EN file administration messages and accessibly announced loading errors", () => {
    expect(Object.keys(en.files).sort()).toEqual(Object.keys(ru.files).sort())
    for (const key of ["workspace", "loadFailed", "uploadFailed", "mkdirFailed", "saving"]) {
      expect(en.files[key as keyof typeof en.files]).toBeTruthy()
      expect(ru.files[key as keyof typeof ru.files]).toBeTruthy()
    }
    expect(ru.files.workspace).toBe("Рабочая область")
    expect(source).toContain('v-if="error" role="alert"')
  })
})
