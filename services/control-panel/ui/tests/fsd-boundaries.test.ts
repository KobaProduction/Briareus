import { describe, expect, test } from "bun:test"
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs"
import { dirname, join, relative, resolve, sep } from "node:path"
import { fileURLToPath } from "node:url"
import ts from "typescript"
import { parse } from "@vue/compiler-sfc"

type Layer = "app" | "pages" | "widgets" | "features" | "entities" | "shared"
type Edge = { from: string; to: string; typeOnly: boolean }
const root = fileURLToPath(new URL("../src/", import.meta.url))
const extensions = [".ts", ".tsx", ".vue"]
const rank: Record<Layer, number> = {
  app: 0, pages: 1, widgets: 2, features: 3, entities: 4, shared: 5,
}

function sources(folder: string): string[] {
  return readdirSync(folder, { withFileTypes: true }).flatMap(entry => {
    const child = join(folder, entry.name)
    if (entry.isDirectory()) return sources(child)
    return extensions.some(extension => child.endsWith(extension)) && !child.endsWith(".d.ts") ? [child] : []
  })
}

function layerOf(file: string): Layer {
  // The Vite bootstrap module is the application entrypoint, not an FSD slice.
  if (file === "main.ts") return "app"
  const name = file.split("/")[0] as Layer
  if (!(name in rank)) throw new Error("Unowned source layer: " + file)
  return name
}

function sliceOf(file: string): string {
  const [layer, first, second, third] = file.split("/")
  if (layer === "app" || layer === "shared") return layer
  if (layer === "pages" && first === "services" && third) return [layer, first, second, third].join("/")
  return [layer, first].join("/")
}

function targetOf(importer: string, specifier: string): string | undefined {
  if (!specifier.startsWith("@/") && !specifier.startsWith(".")) return undefined
  const base = specifier.startsWith("@/")
    ? resolve(root, specifier.slice(2))
    : resolve(dirname(importer), specifier)
  const candidates = [
    base,
    ...extensions.map(ext => base + ext),
    ...extensions.map(ext => join(base, "index" + ext)),
  ]
  return candidates.find(path => existsSync(path) && statSync(path).isFile())
}

function imports(file: string): Edge[] {
  const source = readFileSync(file, "utf8")
  const descriptor = file.endsWith(".vue") ? parse(source, { filename: file }) : undefined
  if (descriptor?.errors.length) throw new Error("SFC parse errors: " + relative(root, file))
  const script = descriptor
    ? [descriptor.descriptor.script?.content, descriptor.descriptor.scriptSetup?.content].filter(Boolean).join("\n")
    : source
  const syntax = ts.createSourceFile(file, script, ts.ScriptTarget.Latest, true)
  const found: Edge[] = []

  const add = (specifier: string, typeOnly = false): void => {
    const target = targetOf(file, specifier)
    if (!target) return
    const to = relative(root, target).split(sep).join("/")
    const from = relative(root, file).split(sep).join("/")
    found.push({ from, to, typeOnly })
  }
  const visit = (node: ts.Node): void => {
    if (ts.isImportDeclaration(node) && ts.isStringLiteral(node.moduleSpecifier))
      add(node.moduleSpecifier.text, node.importClause?.isTypeOnly ?? false)
    if (ts.isExportDeclaration(node) && node.moduleSpecifier && ts.isStringLiteral(node.moduleSpecifier))
      add(node.moduleSpecifier.text, node.isTypeOnly)
    if (ts.isCallExpression(node) && node.expression.kind === ts.SyntaxKind.ImportKeyword
      && node.arguments[0] && ts.isStringLiteral(node.arguments[0]))
      add(node.arguments[0].text)
    ts.forEachChild(node, visit)
  }
  visit(syntax)
  return found
}

const modulePaths = sources(root)
const graph = modulePaths.flatMap(imports)

describe("Control Panel V1 FSD import boundaries (#598)", () => {
  test("no imports point upward or directly into sibling slices", () => {
    const bad = graph.filter(edge => {
      const from = layerOf(edge.from)
      const to = layerOf(edge.to)
      return rank[from] > rank[to] ||
        (from === to && !["app", "shared"].includes(from) && sliceOf(edge.from) !== sliceOf(edge.to))
    })
    expect(bad).toEqual([])
  })

  test("external consumers use a slice public API, not private implementation paths", () => {
    const bad = graph.filter(edge => {
      const layer = layerOf(edge.to)
      if (!["features", "entities", "widgets"].includes(layer)) return false
      if (sliceOf(edge.from) === sliceOf(edge.to)) return false
      const root = sliceOf(edge.to)
      return edge.to !== root + "/index.ts" &&
        !(edge.typeOnly && edge.to === root + "/types.ts")
    })
    expect(bad).toEqual([])
  })

  test("the runtime import graph contains no dependency cycles", () => {
    const adjacency = new Map<string, string[]>()
    for (const edge of graph.filter(edge => !edge.typeOnly)) {
      const children = adjacency.get(edge.from) ?? []
      children.push(edge.to)
      adjacency.set(edge.from, children)
    }
    const visiting = new Set<string>()
    const visited = new Set<string>()
    const stack: string[] = []
    const cycles: string[] = []
    function visit(node: string): void {
      if (visited.has(node)) return
      if (visiting.has(node)) {
        const index = stack.indexOf(node)
        cycles.push([...stack.slice(index), node].join(" -> "))
        return
      }
      visiting.add(node)
      stack.push(node)
      for (const child of adjacency.get(node) ?? []) visit(child)
      stack.pop()
      visiting.delete(node)
      visited.add(node)
    }
    for (const file of modulePaths) visit(relative(root, file).split(sep).join("/"))
    expect(cycles).toEqual([])
  })

  test("the graph includes real consumers of all FSD layers", () => {
    expect(modulePaths.length).toBeGreaterThan(100)
    expect(graph.length).toBeGreaterThan(300)
    const observed = new Set(modulePaths.map(file => layerOf(relative(root, file).split(sep).join("/"))))
    expect([...observed].sort()).toEqual(Object.keys(rank).sort())
  })
})
