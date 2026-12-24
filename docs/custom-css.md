# Custom CSS

How to restyle DroppedNeedle with your own CSS, and which parts of the page you can rely on.

## What it is

Profile > Appearance > Custom CSS takes CSS rules of your own and applies them on top of the app's styles, on every signed-in page (not the sign-in, setup or app connect pages). It changes how the app looks for you alone: other people on the same server, and other accounts on the same browser, never see it.

Your CSS is kept on your account, with your theme, so it follows you to every browser and device you sign in on. Each browser also keeps a copy, so a reload paints your look at once without a flash. Signing out takes it off until you sign in again. A sheet can hold up to 20,000 characters.

If you used custom CSS or picked a theme before they moved to the account, the first sign-in on that browser moves them up by itself.

## Site CSS

An admin can add CSS for the whole server under Settings > Home and look > Site CSS (up to 50,000 characters). It loads on every signed-in page on top of the app's own styles, and your CSS loads on top of it, so your rules win where the two disagree. The site editor runs the same check and offers the same variables and snippets as yours; it keeps no history. A save the server refuses marks the lines it named.

The same section has "Let people add their own CSS", on by default. While it is off, nobody's own CSS is applied or can be saved. Your text is kept, the editor shows it read-only and says custom CSS is turned off on this server, and you can still clear it.

An admin can also turn one person's CSS off: in Settings > Users, the "Quota and custom CSS" button on their row shows whether they have custom CSS, whether it is on, its length and when it was saved, but never the text. Turn off keeps the text and turns "Use my CSS" off, so the person can see what happened and switch it back on.

## The editor

The editor knows CSS: it colours the syntax, numbers the lines, indents with Tab and suggests names as you type, both the theme's `--dn-*` variables and the style hooks below. Tab indents inside the editor; to move on with the keyboard, press Escape and then Tab.

Each part the check would refuse (see below) is underlined on its own line, with the reason on hover and under the editor, and Save stays off until it is gone. The count under the editor shows how many characters you have used.

- **Use my CSS** turns your sheet off and on without deleting it.
- **Live preview**, on by default, applies what you type to the page after a short pause, as long as the check lets it through, so you see a change before you save it. The bar under the editor says when you are looking at unsaved changes. Cancel, or leaving the page, puts your saved sheet back.
- **Save** stores the sheet. The message that confirms it has an Undo button, which puts back the sheet you had before.
- If you leave the page with unsaved changes, the app asks first.

The rail beside the editor (under it on a phone) has four tabs:

- **Themes** switches between **Mine** (your saved named CSS themes with Apply and a menu to update, rename, export, share, or delete each one) and **Shared** (themes other people on this server have shared, with Apply and a menu to fork a private copy).
- **Variables** lists the theme's variables with their values in the theme you are using now, and a swatch for each colour. Type in the filter to narrow the list, and click one to insert `var(--name)` at the cursor.
- **Snippets** inserts a starter rule at the cursor: square corners, compact lists, larger text and no decorations. Each one only uses the style hooks and variables, so it keeps working across releases.
- **History** lists your last 10 saves, newest first, with when each was saved and its length. Restore loads one into the editor without saving it, so you can look at it with live preview and then save or cancel.

## CSS themes

Use **Save as theme** in Profile > Appearance > Custom CSS to snapshot whatever CSS is currently in the editor under a name (1 to 64 visible characters, up to 50 per person; two of your themes cannot share a name that differs only by case, accents, or spacing). Saved themes appear in the **Themes** tab of the editor rail.

- **Apply** puts a snapshot back as your current CSS, switches **Use my CSS** on, records it in History, updates the editor, and shows an 8-second **Undo** toast to restore your previous CSS and enabled state. If the editor has unsaved edits, Apply asks once before replacing them.
- Each theme's menu offers **Update with current CSS** (with a confirm), **Rename**, **Export**, **Share** or **Unshare**, and **Delete**. Later edits to your current CSS never change a snapshot, and deleting a theme leaves your active CSS and save history as they are.
- Your built-in theme (Dark, Light, Midnight, System), site CSS, and other appearance choices never change when you apply a theme. While an admin has turned people's own CSS off, you can still list, rename, share and unshare, and delete your themes, while **Save as theme**, **Apply**, and **Update with current CSS** are disabled and refused.

### Sharing a theme

A theme is private until you share it: its menu's **Share** item does that, and **Unshare** makes it private again. Nothing else shares a theme for you - saving, importing, or applying one never does. A shared theme shows a "Shared" mark in your list.

Every other signed-in person on the server then sees it under **Shared** in the **Themes** tab, attributed only to your chosen display name (or "No display name" if you have not set one; never your login username, account id, or email). Your own shared themes stay in **Mine**, marked "Shared":

- **Apply** puts it on as their current CSS, exactly like applying one of their own themes, Undo toast and all. If their editor has unsaved edits, it asks first.
- **Fork as my theme** (in the row's menu) saves a copy as a new private theme of their own. The copy starts with the shared theme's name, which they can change in the dialog; the usual name rules apply, and the original theme never changes.

Only the owner can edit, share, unshare, or delete a theme. A private theme is invisible to everyone else, admins included: its id answers "not found" on every shared path.

An admin can moderate shared themes under Settings > Home and look > Site CSS, in the "Shared CSS themes" card below the site editor. **Review** opens the theme's CSS in a read-only modal. **Disable** (confirmed first) takes it out of every shared list at once - it then answers "not found" to everyone but its owner, who still sees it marked "Disabled" and can rename, update, unshare or delete it, but cannot share it again until an admin presses **Re-enable** (also confirmed first). Because admin moderation only lists shared themes, unsharing a disabled theme hides it from admins too, so it stays disabled unless deleted. **Delete** removes it after a confirm. Disabling, re-enabling, or deleting a shared theme never changes anyone's current CSS or save history, including the owner's: a sheet someone already applied stays applied. While an admin has turned people's own CSS off, shared themes stay readable, but Apply and Fork are refused, as are saving a new theme or updating a theme's CSS.

### Theme packages: export and import

**Export** in a theme's menu downloads that theme as a JSON package, for your own themes only - private or shared, and also while an admin has the shared theme disabled. Shared themes other people own get no Export. A package (schema version 1) holds exactly:

```json
{
  "schema_version": 1,
  "id": "source-theme-id",
  "revision": 3,
  "content_hash": "lowercase-sha256-of-the-exact-css",
  "name": "My theme",
  "css": ":root { --x: 1px; }"
}
```

There is no visibility or disabled state in a package, and no owner id, email, login username, or other metadata - there is no description, tags, author, or source field yet. Extra fields in a file you import are ignored and never stored.

**Import package** in the Themes header asks for a `.json` package file, then opens a dialog with the package's name ready to edit - change it there when you already have a theme under that folded name. Importing validates the package and creates a **new private** theme of yours: a new local id, revision 1, and a hash the server computes. It never overwrites or changes an existing theme, and it never reuses the package's id or revision as the new theme's own. Because the content hash covers only the CSS, editing the name in the dialog does not affect it.

A file larger than 256 KB, or not a package (not JSON, or missing one of the six fields), is refused before anything is sent. The server then refuses a package whose `schema_version` is not 1, whose source `id` is blank, whose `revision` is below 1, or whose `content_hash` is not the lowercase SHA-256 of the exact `css` in the file. After that the usual rules answer as for a new theme: the name must be 1 to 64 visible characters and must not fold to one of your existing theme names, the CSS must be non-empty, pass the check below, and fit the 20,000-character limit, you may hold at most 50 themes, and imports are refused while an admin has turned people's own CSS off (listing and exporting still work). A refused import writes nothing and the reason shows in the dialog.

## Import and download

Import loads a `.css` file from your device into the editor. It replaces what is there but is not saved until you press Save. A file longer than 20,000 characters is refused.

Download saves what is in the editor as `droppedneedle.css`.

## If something goes wrong

A sheet can hide or cover parts of the page. Any of these gets you out:

- Add `?nocustomcss=1` to the address and load it, for example `https://music.example.com/profile?nocustomcss=1`. Your CSS and the site CSS stay off until the next full reload, so you can fix your sheet, turn it off or clear it.
- Turn off "Use my CSS".
- Press Undo on the message that confirmed the save, or Restore an earlier save from History.
- Ask an admin: they can turn your CSS off from Settings > Users, without seeing it.

## What the check refuses, and why

A sheet runs on every page you open, so nothing in it may reach outside the app: a sheet that could load an image or a font from another address would tell that address when and where you use DroppedNeedle. The server checks every sheet before it saves it, and the browser runs the same check before it applies one and while you type. A sheet is refused, with what was not allowed, when it holds:

- `url()`, `image-set()` or any other CSS function outside the set that only computes values: colours (`rgb()`, `oklch()`, `color-mix()` and the like), gradients, maths (`calc()`, `var()`, `min()`, `clamp()` and the like), transforms, filters, shapes, timing functions, grid functions and selector functions such as `:is()` and `:has()`;
- a backslash, because an escape can spell any name (`u\72l(` is `url(`);
- `@import` or `@font-face`.

The check also reads strings and comments, so a `url(` inside a comment is refused too, and a few harmless functions such as `sqrt()` or `@supports selector()` are not on the list.

## Style hooks

Key regions of the app carry a `data-part` attribute. These names are kept across releases: renaming or removing one is announced in the release notes. Anything else, such as class names and the structure of the markup, may change in any release, so a rule that targets it can stop working after an upgrade.

Target the attribute with an attribute selector:

```css
[data-part="media-tile-title"] {
  font-size: 0.8rem;
}

[data-part="page-header"] [data-part="button"] {
  border-radius: 0;
}
```

| Name                  | What it is                                                      |
| --------------------- | --------------------------------------------------------------- |
| `shell`               | The signed-in app: sidebar and page column together.            |
| `sidebar`             | The navigation rail on the left, from tablet width up.          |
| `top-bar`             | The bar along the top with search, status and the theme switch. |
| `bottom-bar`          | The navigation bar along the bottom on a phone.                 |
| `player-bar`          | The player along the bottom while something plays.              |
| `player-bar-now`      | The player's now-playing art, title and artist.                 |
| `player-bar-controls` | The player's playback controls.                                 |
| `page`                | The page content area beside the sidebar and under the top bar. |
| `page-header`         | A browse page's title block.                                    |
| `page-title`          | The title inside a page's header.                               |
| `section-head`        | A shelf's heading row, with its See all link.                   |
| `section-head-title`  | The title inside a shelf's heading row.                         |
| `card`                | A panel that groups content.                                    |
| `media-tile`          | An album, artist or playlist tile in a grid or shelf.           |
| `media-tile-art`      | A tile's cover or photo.                                        |
| `media-tile-title`    | A tile's name under its art.                                    |
| `modal`               | A dialog's box.                                                 |
| `button`              | A button, or a link drawn as one.                               |

## Variables

The app's own colours are CSS variables set for each theme, so one rule can recolour every place that uses them. Set them on `:root, [data-theme]` so the rule wins in every theme, or on `[data-theme="light"]` and the like for one theme only. The Variables tab shows each one's value in the theme you are using.

| Variable                  | What it colours                                         |
| ------------------------- | ------------------------------------------------------- |
| `--dn-muted`              | Secondary text.                                         |
| `--dn-title`              | Display headings.                                       |
| `--dn-action`             | The fill of the one main action on a screen.            |
| `--dn-action-content`     | The text on that fill.                                  |
| `--dn-action-edge`        | The main action's outline.                              |
| `--dn-paper`              | The light paper islands, such as an album's track list. |
| `--dn-paper-content`      | The text on paper.                                      |
| `--dn-paper-tile`         | A dark tile on paper.                                   |
| `--dn-paper-tile-content` | The text on a dark tile on paper.                       |
| `--dn-paper-border`       | Edges on paper.                                         |
| `--dn-focus`              | The keyboard focus ring.                                |
| `--dn-edge`               | Input and switch edges.                                 |
| `--dn-line`               | Plain dividers.                                         |
| `--dn-selected`           | The background of a selected row or choice.             |
| `--dn-frit`               | The dot frame and halftone prints.                      |
| `--dn-frit-opacity`       | How strongly those dots show; 0 hides them.             |
| `--dn-vinyl`              | The record behind a sleeve.                             |
| `--dn-vinyl-groove`       | The grooves on that record.                             |
| `--dn-arm`                | The turntable's tonearm.                                |

On the Listening Room's deck, the playing cover's colour overrides `--dn-vinyl` and `--dn-vinyl-groove` while "Colour the record" is on.

The daisyUI colours (`--color-base-100` for the page, `--color-base-200` and `--color-base-300` for surfaces, `--color-base-content` for text, `--color-primary`, `--color-error` and so on) and the corner radii (`--radius-box`, `--radius-field`, `--radius-selector`) can be set the same way. They are part of the theme rather than a promise, so a release may rename one.

## Examples

Square corners everywhere, and a softer muted text:

```css
:root,
[data-theme] {
  --radius-box: 0;
  --radius-field: 0;
  --radius-selector: 0;
  --dn-muted: oklch(70% 0.02 140);
}
```

Larger album and artist names in grids:

```css
[data-part="media-tile-title"] {
  font-size: 0.9375rem;
  font-weight: 600;
}
```

A different accent in the light theme only:

```css
[data-theme="light"] {
  --dn-title: rgb(120 40 140);
  --color-primary: rgb(120 40 140);
}
```

No dot frame or halftone prints:

```css
:root,
[data-theme] {
  --dn-frit-opacity: 0;
}
```
