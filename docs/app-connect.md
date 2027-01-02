# Signing in apps from the browser

A music app can sign a person in through the browser instead of asking them to create an app-password and type it on their phone. The app opens a DroppedNeedle page, the person signs in if they need to and taps Allow, and the app receives the credential the admin approved for it. Subsonic and Jellyfin clients receive an app password. Clients that use the DroppedNeedle API can receive a device session.

This is the OAuth 2.0 authorization code flow with PKCE for native apps ([RFC 6749](https://www.rfc-editor.org/rfc/rfc6749), [RFC 7636](https://www.rfc-editor.org/rfc/rfc7636), [RFC 8252](https://www.rfc-editor.org/rfc/rfc8252)), so standard app libraries such as AppAuth work with it.

## Contents

- [For admins](#for-admins)
- [For app authors](#for-app-authors)
- [Device authorization](#device-authorization)

## For admins

It is off until you list an app. Under Settings > Apps and keys > Sign-in from apps, add each app with:

- **Client ID**: what the app sends as `client_id`. The app's maker tells you this. Up to 64 lower-case letters, digits, `.`, `_` and `-`, starting with a letter or digit.
- **Name**: what the person sees at sign-in and in their list of connected apps or sessions, such as `My Player`. It is never taken from the app's request.
- **Return addresses**: where the browser hands the result back, one per line, matched exactly. Each one is an `https` address or a private scheme named after a domain the app's maker owns, such as `com.example.player:/connect`. The app's maker tells you these too.
- **Access type**: choose an app password for a Subsonic or Jellyfin app (the default for existing registrations), or a device session for an app that uses the DroppedNeedle API. A device session can act with the signed-in user's permissions, including administrator permissions for an admin. Enable it only for apps you trust with that level of access.
- **Sign in with a code** (device sessions only): lets the app link a device by short code ([Device authorization](#device-authorization)). It needs an HTTPS public address under Settings > Network. Return addresses are optional for an app that only signs in this way.
- **Approve codes in the app** (needs **Sign in with a code**): lets a person signed in to that app on one device approve another device's short code for the same app from inside the app, without opening a browser. A stolen device token can then link another device of that app for 30 days, though revoking or signing out the first device also signs out any device it approved, and an approved device cannot approve others. Turn it on only for apps you trust with that.

Registration is per DroppedNeedle instance. Everyone on the instance can then sign in to the registered app using their usual browser login. An instance using OIDC continues to use its existing provider configuration. If a reverse proxy also requires browser sign-in, the app still needs to reach the token endpoint and the API from outside the browser. A browser-only proxy session does not travel with the app.

An instance can register up to eight apps with four return addresses each. Removing every registration turns off new app sign-ins. Each account can have up to 25 active device sessions issued through App Connect.

The person confirms every time, even when already signed in. A private return scheme can be claimed by another app on the same phone. Only tap Allow after starting sign-in in the intended app. App authors can use a platform-verified HTTPS return address to bind the callback to their app. Browser sign-ins need a normal browser session: a device token cannot allow them or create an app-password. Device-code sign-ins also require a browser session unless **Approve codes in the app** is switched on for that app.

Signing in again with the same account, app and device name replaces that device's credential. Removing an app or a return address stops new sign-ins. To end existing access, revoke app passwords under Profile > Apps and sharing > App-passwords and device sessions under Profile > Account > Signed in.

## For app authors

Ask the server's admin to list your app with your client ID and return addresses. Then:

**1. Open the authorization page** in the system browser (a custom tab, not a web view):

```
https://<server>/connect?response_type=code&client_id=<id>&redirect_uri=<address>
  &code_challenge=<challenge>&code_challenge_method=S256&state=<state>&name=<device>
```

`code_challenge` is the base64url SHA-256 of your verifier (43 characters, no padding); only `S256` is taken. `state` is required, up to 512 bytes, and comes back unchanged. `name` is optional: the device name shown to the person and included in the credential's label. Other parameters (`scope`, `nonce`) are ignored. With a base path, both the authorization page and token endpoint sit under it.

For a device session, reuse a stable, recognisable device name on each sign-in. Two installs using the same account, client ID and device name replace each other's session. A device name is cut to 80 characters for a device session and 128 for an app password, and the label (app name, separator and device name) is cut to the same length.

Generate a fresh verifier and unpredictable state for each attempt. Keep them with the server address until the callback arrives. Verify the returned state before sending the code and verifier to that same server.

The browser comes back to your return address with `code` and `state`, or with `error=access_denied` when the person cancels, or `error=invalid_request` or `error=unsupported_response_type` for a request that could not be used. An unlisted client or return address is never sent back to.

**2. Trade the code** within two minutes. It works once:

```
POST https://<server>/api/v3/auth/app-connect/token
Content-Type: application/x-www-form-urlencoded

grant_type=authorization_code&code=<code>&redirect_uri=<address>&client_id=<id>&code_verifier=<verifier>
```

An app-password registration receives a `200` response like this:

```json
{ "access_token": "<app-password>", "token_type": "Bearer", "username": "<login name>", "credential_kind": "app_password" }
```

A DroppedNeedle API registration receives a bearer token with an expiry in seconds. For example:

```json
{ "access_token": "<device-session>", "token_type": "Bearer", "username": "<login name>", "credential_kind": "device_session", "expires_in": 2592000 }
```

A refusal is `400` with `{"error": "<code>"}`:

- `invalid_request`: the body is not a form, or a parameter is missing or sent twice.
- `unsupported_grant_type`: the grant type is not `authorization_code`.
- `invalid_client`: no app with this client ID is listed (also when sign-in from apps is off).
- `invalid_grant`: the code is unknown, used or expired, or does not match the client ID, return address or verifier. This uses up the code.

The other refusals are checked before the code is looked at, so they leave it to expire after two minutes.

Trades are rate limited per address (`429` with `Retry-After`).

**3. Use the credential for the registered API.** `credential_kind` says which kind the admin registered: `device_session` or `app_password`. A native API client should check it is `device_session` before saving the token. For a device session, send `Authorization: Bearer <access_token>` on requests to the same server's `/api/v3`. Store it in the platform credential store. Start a new browser sign-in when it expires or is revoked. A device session cannot authorize another app (for approving its own app's device codes, see [Device authorization](#device-authorization)).

For an app password, the credential does not expire. In Subsonic apps send it as `apiKey`, or as the password next to `username` (`u` with `p`, or with `t` and `s`). In Jellyfin apps sign in with `username` and it as the password. It works only on those APIs, never on `/api/v3`: `token_type` says `Bearer` only because app libraries expect it. An account with no login name gets its user id as `username`; for those, send the token as `apiKey`.

For AppAuth, set the authorization endpoint to `https://<server>/connect` and the token endpoint to `https://<server>/api/v3/auth/app-connect/token`. There is no discovery document.

For scripts and manually issued device tokens, see [Tokens for scripts](accounts-and-sign-in.md#tokens-for-scripts).

## Album covers for v3 apps

Use `GET /api/v3/covers/album/{album_id}?size=500` with the local library album ID and your usual device bearer session. DroppedNeedle chooses between the album's own artwork and the online cover according to Settings > Metadata > Local covers first. Pass the album's `cover_version` as `v` when you have it: local covers cache briefly (revalidating when `v` is older than the current local art), and remote archive covers cache for a day. A 202 response means the cover is still loading; retry with backoff. A 204 means no cover is available; servers before this change answer 404 instead, so treat both the same way. Clients that support older servers can check the server's OpenAPI document for this route or keep their existing artwork paths for those versions. The `/api/v3/library/albums/{id}/artwork` route serves the local file or embedded picture directly.

## Looking things up in the library

These v3 routes answer 204 with no body when there is nothing to find: `GET /api/v3/library/artists/{id}` and `GET /api/v3/library/albums/match/{mbid}` when the library holds no such artist or album, and `GET /api/v3/library/tracks/{id}/lyrics` when the track has no lyrics. Servers before this change answer 404 instead, so treat both the same way. A track id the library doesn't know is still a 404.

## Device authorization

An app can also link a device by short code ([RFC 8628](https://www.rfc-editor.org/rfc/rfc8628)), with no return address: the app shows a code, and the person approves it in a browser on any device. This suits TVs, consoles and command-line clients as well as phone apps. The browser flow above keeps working for the app's return addresses.

To turn it on, the admin chooses the device-session access type and switches on **Sign in with a code** for the app. The server's HTTPS address must be listed under Settings > Network > Public address. Behind a reverse proxy, trust the proxy so it can forward the original host and HTTPS scheme. The approval link uses that address and the server's base path.

1. Read `GET /api/v3/auth/providers?client_id=<id>`. When `device_authorization` is true, the app can link a device at this address. When it is false, use the browser sign-in.
2. Send `client_id` and an optional device `name` as form data to `POST /api/v3/auth/app-connect/device`. Show `user_code` and `verification_uri`. An app with a browser can open `verification_uri_complete`, and a TV can show it as a QR code. The link only fills in the short code: the person still signs in and approves the named device. Keep `device_code` private. A refusal is a 400 with `{"error": ...}`: `invalid_client` when the app is not allowed, or `temporarily_unavailable` when too many sign-ins are waiting (start again shortly). A 409 means the server has no HTTPS public address for the address the app used.
3. Poll `POST /api/v3/auth/app-connect/token` with the form fields `grant_type=urn:ietf:params:oauth:grant-type:device_code`, `client_id` and `device_code`. Wait at least `interval` seconds between polls and add five seconds after `slow_down`. Keep waiting on `authorization_pending`. Stop on `access_denied`, `expired_token` or `invalid_grant`. A successful poll returns the usual revocable `device_session`. Trust a verification link only when it points at the same HTTPS server the app is connected to.

Starts, code attempts and polls are rate limited. A code expires after five minutes and trades once. A server restart clears approvals that are still waiting. The person who approved can revoke the device under Profile > Account > Signed in.

### Approving codes from inside the app

When the admin also turns on **Approve codes in the app** for an app, a signed-in device of that app can approve another device's code without opening a browser:

1. After scanning the QR code (or reading the short code), call `POST /api/v3/auth/app-connect/device/request` with `Authorization: Bearer <access_token>` and `{"user_code": "<code>"}`.
   - `200` returns the app name, device name and `request_id`: show the approval prompt inside the app.
   - `403` means this session cannot approve the code in the app (the switch is off, the session was itself approved in-app, it is a manual token, the code belongs to another app, or it matches this device's own key): open `verification_uri_complete` in the browser instead.
2. After the person confirms, call `POST /api/v3/auth/app-connect/device/decision` with the same Bearer token and `{"user_code": "<code>", "request_id": "<request_id>", "approved": true}` (or `false` to deny).

Only a device session issued to the same `client_id` through a normal browser sign-in (or browser-approved code) can approve, and an admin must turn on **Approve codes in the app** for that app. Codes for another app, manually issued device tokens, and sessions that were themselves approved from an app all receive `403`. Apps using in-app approval must send a distinct device `name` on every device: a device cannot approve a code with its own device key, so an unnamed phone and an unnamed TV share the same key and are refused with `403`. Approving a device name that is already in use replaces that device's existing session (the `200` view sets `replaces_existing` so the app can show it).

If the approving device is revoked or signed out before the new device polls, the trade fails with `invalid_grant`. Revoking or signing out the approving device also signs out every device it approved; signing the approving device in again to replace its own session keeps previously approved devices signed in.
