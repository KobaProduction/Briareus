import { describe, expect, test } from "bun:test"
import { globalSkillScope, grantAllowedAt, grantState, setExactGrant, validGrantScope, scopeCovers } from "../src/shared/lib/skill-permissions"

describe("skill delegation scopes", () => {
  const root = globalSkillScope()
  const source = {source:"workflow",package:null,skill:null}
  const skill = {source:"workflow",package:"pack",skill:"demo"}
  test("narrow grants cannot grant sibling or parent authority", () => {
    expect(scopeCovers(root,skill)).toBe(true)
    expect(scopeCovers(source,skill)).toBe(true)
    expect(scopeCovers(skill,source)).toBe(false)
    expect(scopeCovers(skill,{...skill,skill:"other"})).toBe(false)
    expect(validGrantScope({source:null,package:"pack",skill:null})).toBe(false)
    expect(grantAllowedAt("activate",skill)).toBe(false)
    expect(grantAllowedAt("import",skill)).toBe(false)
  })
  test("exact toggles preserve inherited grants", () => {
    const grants=setExactGrant([],"edit",source,true)
    expect(grantState(grants,"edit",skill)).toBe("inherited")
    expect(grantState(setExactGrant(grants,"edit",skill,false),"edit",skill)).toBe("inherited")
    expect(grantState(setExactGrant(grants,"edit",source,false),"edit",skill)).toBe("none")
    expect(() => setExactGrant([], "activate", skill, true)).toThrow()
  })
})
