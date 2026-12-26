import { describe, expect, test } from "bun:test"
import { readFileSync } from "node:fs"
import { fileURLToPath, URL } from "node:url"
import { parse } from "@vue/compiler-sfc"
import en from "../src/shared/i18n/locales/en"
import ru from "../src/shared/i18n/locales/ru"

function template(relative: string): string {
  const source = readFileSync(fileURLToPath(new URL("../src/" + relative, import.meta.url)), "utf8")
  const result = parse(source)
  expect(result.errors).toEqual([])
  expect(result.descriptor.template).toBeTruthy()
  return result.descriptor.template!.content
}

describe("P1 mobile administration UI contracts (#600)", () => {
  test("Connections has a mobile list with immediately reachable copy/connect actions and a separate desktop table", () => {
    const source = template("features/mcp-services/ServiceCatalog.vue")
    const mobile = source.split('class="md:hidden"')[1]?.split('class="hidden h-[min(62vh,560px)]')[0]
    expect(mobile).toBeTruthy()
    expect(mobile).toContain('<ul v-else')
    expect(mobile).toContain('v-for="record in rows"')
    expect(mobile).toContain('role="status"')
    expect(mobile).toContain('t("services.empty")')
    expect(mobile).toContain('t("services.connect")')
    expect(mobile).toContain('t(\'services.copyAddress\'')
    expect(mobile?.match(/:disabled="!record\.connected \|\| !url\(record\)"/g)).toHaveLength(2)
    expect(source).toContain(':aria-label="t(\'services.showUnavailable\')"')
    expect(source).toContain('<DataTable :columns="columns" :table-label="t(\'services.title\')" :data-source="rows"')
    expect(source).toContain('<TooltipContent>{{ url(record) ?? undefined }}</TooltipContent>')
    expect(en.services.connect).toBeTruthy()
    expect(ru.services.connect).toBeTruthy()
  })

  test("Server Files constrains long labels to one virtual row without modifying addressed paths", () => {
    const source = template("pages/services/infrastructure/server/ServerFilesPage.vue")
    expect(source).toContain('row-key="path"')
    expect(source).toContain(':scroll-y="600"')
    expect(source).toContain('virtual')
    expect(source).toContain('v-if="record.type === \'directory\'"')
    expect(source).toContain('truncate whitespace-nowrap')
    expect(source).not.toContain('style="overflow: hidden"')
    expect(source).toContain('<TooltipContent>{{ record.name + \'/\' }}</TooltipContent>')
    expect(source).toContain('<TooltipContent>{{ record.name }}</TooltipContent>')
    expect(source).toContain('@click="load(record.path)"')
    expect(source).toContain('@click="remove(record)"')
  })
})
