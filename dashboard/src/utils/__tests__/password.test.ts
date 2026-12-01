import { describe, expect, it } from 'vitest'
import { PASSWORD_POLICY_HINT, passwordPolicyError } from '@/utils/password'

// The same cases the Manager pins in `password.rs`: the dashboard mirrors the
// server's policy, so the two must agree on every one of them.
describe('passwordPolicyError', () => {
  it('accepts a password with every class', () => {
    expect(passwordPolicyError('Str0ng!Passw0rd')).toBeNull()
    expect(passwordPolicyError('Ab1!Ab1!')).toBeNull() // exactly eight
  })

  it('names the first rule that fails', () => {
    expect(passwordPolicyError('Sh0rt!')).toBe('Password must be at least 8 characters')
    for (const missingAClass of [
      'alllowercase1!',
      'ALLUPPERCASE1!',
      'NoDigitsHere!!',
      'NoSymbol12345',
    ]) {
      expect(passwordPolicyError(missingAClass), missingAClass).toContain(
        'uppercase, lowercase, a digit, and a symbol',
      )
    }
    expect(passwordPolicyError('Has Space1!x')).toBe('Password must not contain whitespace')
  })

  it('counts characters, not UTF-16 units or bytes', () => {
    // Six characters (twelve bytes): not "at least 8".
    expect(passwordPolicyError('Aa1啊啊啊')).toBe('Password must be at least 8 characters')
    // An astral character is one character, not two.
    expect(passwordPolicyError('Aa1!😀😀😀')).toBe('Password must be at least 8 characters')
    // Enough characters; non-ASCII counts as a symbol.
    expect(passwordPolicyError('Aa1啊啊啊啊啊')).toBeNull()
  })

  it('has a hint that states every rule', () => {
    expect(PASSWORD_POLICY_HINT).toMatch(/8 characters/)
    expect(PASSWORD_POLICY_HINT).toMatch(/uppercase/)
    expect(PASSWORD_POLICY_HINT).toMatch(/lowercase/)
    expect(PASSWORD_POLICY_HINT).toMatch(/digit/)
    expect(PASSWORD_POLICY_HINT).toMatch(/symbol/)
    expect(PASSWORD_POLICY_HINT).toMatch(/No spaces/)
  })
})
