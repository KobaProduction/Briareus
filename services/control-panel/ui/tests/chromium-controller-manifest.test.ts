import { expect,test } from "bun:test"

interface ControllerManifest {
  services: Record<string,{
    profiles:string[]; environment:Record<string,string>; network_mode:string; pull_policy:string
    read_only:boolean; cap_drop:string[]; security_opt:string[]; ports?:string[]; privileged?:boolean
    volumes:string[]; user:string; image:string; restart:string; build?:unknown; depends_on?:unknown
  }>
  volumes:Record<string,{external:boolean}>
}

const path="../../resource-controls/owner/"
const manifest=Bun.YAML.parse(await Bun.file(new URL(path+"compose.staging.yaml",import.meta.url)).text()) as ControllerManifest
const service=manifest.services["chromium-resource-controller"]

test("standalone controller is opt-in and can't reach host or Docker",()=>{
  expect(service.profiles).toEqual(["resource-controller"])
  expect(service.environment.BRIAREUS_CHROMIUM_CONTROLLER_ENABLED).toBe("${BRIAREUS_CHROMIUM_CONTROLLER_ENABLED:-0}")
  expect(service.network_mode).toBe("none")
  expect(service.pull_policy).toBe("never")
  expect(service.image).toBe("briareus-resource-controller:local-reviewed")
  expect(service.restart).toBe("no")
  expect(service.read_only).toBe(true)
  expect(service.cap_drop).toEqual(["ALL"])
  expect(service.security_opt).toEqual(["no-new-privileges:true"])
  expect(service.ports ?? []).toEqual([])
  expect(service.privileged ?? false).toBe(false)
  expect(service.user).toBe("1000:1000")
  expect(service.build).toBeUndefined()
  expect(service.depends_on).toBeUndefined()
})
test("controller shares only predefined internal sockets and readonly scope",()=>{
  expect(service.volumes).toEqual([
    "controller-scope:/etc/briareus-resource-controller:ro",
    "controller-socket:/run/briareus-resource-controller",
    "publisher-socket:/run/briareus-resource-publisher:ro",
    "observer-socket:/run/briareus-resource-observer:ro",
  ])
  expect(Object.values(manifest.volumes).every(v=>v.external===true)).toBe(true)
  expect(Object.keys(manifest.services)).toEqual(["chromium-resource-controller"])
})
test("opt-in Docker target does not replace the default Panel entrypoint",async()=>{
  const text=await Bun.file(new URL("../../api/Dockerfile",import.meta.url)).text()
  const owner=await Bun.file(new URL(path+"Dockerfile.resource-controller",import.meta.url)).text()
  const mainIgnore=await Bun.file(new URL("../../api/Dockerfile.dockerignore",import.meta.url)).text()
  const ownerIgnore=await Bun.file(new URL(path+"Dockerfile.resource-controller.dockerignore",import.meta.url)).text()
  expect(owner).toContain("FROM debian:bookworm-slim AS resource-controller")
  expect(owner.match(/ENTRYPOINT.*$/gm)?.at(-1)).toBe('ENTRYPOINT ["/usr/local/bin/briareus-resource-controller"]')
  expect(text.match(/ENTRYPOINT.*$/gm)?.at(-1)).toBe('ENTRYPOINT ["/usr/local/bin/briareus-control-panel-api"]')
  expect(text).not.toContain("AS resource-controller")
  expect(owner.match(/^COPY (?!\-\-from=).*$/gm)).toEqual(text.match(/^COPY (?!\-\-from=).*$/gm))
  expect(ownerIgnore).toBe(mainIgnore)
})
