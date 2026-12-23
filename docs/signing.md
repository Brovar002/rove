# Signing a macOS release

Rove distributes a Developer ID application inside a signed, notarized DMG. The [release workflow](../.github/workflows/macos.yml) uses this path only for a push of a matching version tag. Local builds, pull requests, branch pushes and manual previews need no Apple credentials. The original `v0.1.0-alpha` DMG retains its ad hoc signature.

## Choose a publisher

The [Developer ID Application certificate](https://developer.apple.com/help/account/certificates/create-developer-id-certificates/) identifies the publisher and Apple team. People inspecting the signature can see that identity. Apps signed by the same team share a Team ID even if the certificates, passwords and bundle IDs differ. Use a different Apple team if publisher separation is required.

Use a separate Apple app-specific password for Rove. It can be revoked independently. Its label does not restrict it to a bundle ID or limit it to notarization. This workflow needs no App Store Connect API key.

## Protect the environment first

1. In GitHub, open **Settings → Environments → New environment**. Use the exact name `macos-release`.
2. Under **Deployment branches and tags**, choose **Selected branches and tags**. Add one rule of type **Tag** with the pattern `v*`. Leave the branch list empty. Save the rules before adding secrets. Verify that only this tag rule is listed.
3. Restrict who can create, move or delete release tags. Review workflow changes before tagging a commit. If more people can push tags, consider requiring a reviewer for this environment. This adds an approval step.
4. Add the five values below as **Environment secrets** in `macos-release`. Keep them out of repository-wide secrets, variables, workflow files and pull requests.

[GitHub environment protection](https://docs.github.com/en/actions/how-tos/deploy/configure-and-manage-deployments/manage-environments) is separate from the event checks in the workflow. Any workflow on a permitted ref that targets this environment can request its secrets. Only tag commits you trust.

## Prepare the five secrets

| Environment secret | Value |
| --- | --- |
| `MACOS_CERTIFICATE_P12` | Base64 of a password-protected PKCS#12 export containing one Developer ID Application certificate and its private key |
| `MACOS_CERTIFICATE_PASSWORD` | The unique password chosen when exporting the PKCS#12 file |
| `APPLE_TEAM_ID` | The ten-character Team ID in Apple Developer membership details, also shown on the certificate |
| `APPLE_ID` | The Apple Account email used to submit software for that team |
| `APPLE_APP_PASSWORD` | A new app-specific password for notarization, distinct from both the Apple Account password and the PKCS#12 password |

**Certificate.** On the Mac that created the certificate request, open **Keychain Access → login → My Certificates**. Expand the intended **Developer ID Application** identity and confirm that it has a private key. Select only that identity, choose **File → Export Items**, and save a password-protected `.p12` in a private folder outside the checkout. Choose a strong unique export password. A downloaded `.cer` alone cannot sign software. Keep an encrypted backup and never share the export or its Base64 text in chat or logs.

**Notarization.** At [account.apple.com](https://account.apple.com/), open **Sign-In and Security → App-Specific Passwords**. Generate one named `Rove Notarization`. Apple requires two-factor authentication. Save it directly into the environment secret. You can [revoke it separately](https://support.apple.com/en-us/102654). Changing the primary Apple Account password also revokes existing app-specific passwords.

### Upload from a Mac

If GitHub CLI is already authenticated, run these commands inside your own checkout. Confirm the repository first. Replace the example file path with your export. The first command that sets a secret pipes the encoded certificate directly to GitHub CLI. Paste the remaining values only at its hidden prompts.

```sh
gh repo view --json nameWithOwner --jq .nameWithOwner
base64 -i "$HOME/Private/Rove.p12" | gh secret set MACOS_CERTIFICATE_P12 --env macos-release
gh secret set MACOS_CERTIFICATE_PASSWORD --env macos-release
gh secret set APPLE_TEAM_ID --env macos-release
gh secret set APPLE_ID --env macos-release
gh secret set APPLE_APP_PASSWORD --env macos-release
gh secret list --env macos-release
```

Alternatively use **Add environment secret** in the GitHub UI. The certificate value must be Base64. On a private Mac with clipboard history and sharing disabled, copy it with `base64 -i "$HOME/Private/Rove.p12" | pbcopy`, paste directly into the secret field, then clear the clipboard with `pbcopy < /dev/null`. Base64 is reversible. Protect it like the file itself.

## What happens on a release tag

1. The build job verifies the version, tests the code and builds the application. It transfers the exact bundle as a one-day Actions artifact by ID. The intermediate artifact uses an ad hoc signature.
2. Both Linux builds must pass their tests and report the same commit as the Mac build. On a fresh hosted Mac, the signing job checks the tag checkout against the tested commit, restores the executable bit and checks the binary digest, resources, architecture and bundle layout.
3. The [signing script](../scripts/sign_macos.py) imports the identity into a temporary keychain, signs the app with Hardened Runtime and a secure timestamp, then removes the keychain. Disk image creation runs without signing credentials. A fresh temporary keychain signs the finished DMG.
4. Only the notarization step receives the app-specific password. It submits the signed DMG using [Apple notarytool](https://developer.apple.com/documentation/security/customizing-the-notarization-workflow) and waits up to 90 minutes for an explicit `Accepted` result. Apple processes the application inside the image.
5. The final step attaches and validates the ticket, checks the DMG and mounted application with Gatekeeper, verifies the installer layout and computes `SHA256SUMS` over the final bytes. The publish job combines this verified artifact with the two tested Linux archives and writes the shared checksums. It is the only job with repository write permission.

A missing secret, a mismatched identity or a failed check stops publication. There is no unsigned fallback. The workflow never replaces assets on an existing release. Prepare a **new version** as described in [Packaging Rove](releasing.md) for a new release. Re-running an older workflow uses that run's original commit.

## Diagnose a failed release

The public workflow reports the failing operation and, when available, an exit code. The signing tools keep certificate details, Apple submission IDs and raw responses out of the log. The publisher identity and Team ID remain visible in the distributed signature. Do not enable shell tracing or dump the environment when troubleshooting a release.

- **No valid identity** — check the certificate type, expiration, private key, Team ID and export password. Export just one identity.
- **Notarization rejected or timed out** — run `xcrun notarytool history` on your Mac with your own credentials. Match the DMG name and submission time, then use its ID with `xcrun notarytool info` or `xcrun notarytool log`. Keep detailed logs private. Apple can continue processing after the client timeout. Rerunning the signing job signs a new disk image and starts a new submission.
- **Retry** — after fixing credentials, rerun failed jobs while the input artifact is available. If it has expired, rerun all jobs. For code changes, issue a new version tag.
- **First distribution check** — download the published DMG on a clean Mac using a browser, drag Rove into Applications and open it. macOS can still show the normal first-launch confirmation.
