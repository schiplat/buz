/**
 * The password policy, mirrored from the Manager (`password.rs`,
 * `validate_password_complexity`) so a form can say what is wrong before the
 * round trip. The server is the authority — it applies the same rule when the
 * first admin is set up, when a user changes their own password, and when an
 * administrator creates a user or resets a password.
 */

/** One line for the hint under a password field. */
export const PASSWORD_POLICY_HINT =
  'At least 8 characters, with an uppercase letter, a lowercase letter, a digit and a symbol. No spaces.'

/** The first rule `password` breaks, or `null` when it satisfies the policy. */
export function passwordPolicyError(password: string): string | null {
  // Characters, not UTF-16 units: matches the server's `chars().count()`.
  if ([...password].length < 8) return 'Password must be at least 8 characters'
  const everyClass =
    /[a-z]/.test(password) &&
    /[A-Z]/.test(password) &&
    /[0-9]/.test(password) &&
    /[^A-Za-z0-9\s]/.test(password)
  if (!everyClass) {
    return 'Password must include uppercase, lowercase, a digit, and a symbol (e.g. !@#$%)'
  }
  if (/\s/.test(password)) return 'Password must not contain whitespace'
  return null
}
