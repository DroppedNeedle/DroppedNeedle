import { describe, expect, it } from 'vitest';
import { extractCardHtml, lintCardCode, lintLine, pastedLine } from './paste';

const CARD = [
	'<script type="application/json" id="dn-card">',
	'{ "api": 1, "name": "Hi-Fi Deck" }',
	'</script>',
	'<div id="deck"></div>',
	'<script type="module">',
	'  dn.log("ready");',
	'</script>'
].join('\n');

describe('taking a card from a paste', () => {
	it('takes the fenced card out of an agent reply and counts the chatter left out', () => {
		const reply = [
			"Here's your card. It reads what's playing.",
			'',
			'```html',
			CARD,
			'```',
			'Paste it into DroppedNeedle.',
			'Let me know if you want changes.'
		].join('\n');
		const taken = extractCardHtml(reply);
		expect(taken).toEqual({ ok: true, html: CARD, leftOut: 3 });
		expect(pastedLine(3)).toBe(
			'Took the HTML from your paste (3 lines of text around it left out).'
		);
	});

	it('prefers the block holding the manifest over an earlier code block', () => {
		const reply = [
			'```css',
			'.deck { gap: 1rem; }',
			'```',
			'And the card:',
			'```',
			CARD,
			'```'
		].join('\n');
		const taken = extractCardHtml(reply);
		expect(taken.ok && taken.html).toBe(CARD);
	});

	it('keeps a fence an agent never closed', () => {
		const taken = extractCardHtml(['Sure:', '```html', CARD].join('\n'));
		expect(taken).toEqual({ ok: true, html: CARD, leftOut: 1 });
	});

	it('trims chatter around a paste with no fences, and refuses one with no HTML', () => {
		expect(extractCardHtml(['Here you go:', CARD, 'Enjoy!'].join('\r\n'))).toEqual({
			ok: true,
			html: CARD,
			leftOut: 2
		});
		expect(extractCardHtml('make me a card please').ok).toBe(false);
		expect(extractCardHtml('   ').ok).toBe(false);
	});
});

describe('the paste-time linter', () => {
	it('flags each blocked browser feature on its line with the dn call to use', () => {
		const code = [
			'<script type="module">',
			"  const answer = await fetch('/api/v3/me');",
			'  const socket = new WebSocket("ws://example");',
			'  const xhr = new XMLHttpRequest();',
			"  localStorage.setItem('k', 1); sessionStorage.clear();",
			'  console.log(document.cookie);',
			'  window.top.location = "/"; window.parent.postMessage(1, "*");',
			'  alert("hi"); if (window.confirm("sure?")) prompt("name");',
			'</script>'
		].join('\n');
		expect(lintCardCode(code).map(lintLine)).toEqual([
			'Line 2: fetch() is blocked. Use dn.feed or dn.plugin.',
			'Line 3: WebSocket is blocked. Use dn.feed or dn.plugin.',
			'Line 4: XMLHttpRequest is blocked. Use dn.feed or dn.plugin.',
			'Line 5: localStorage is blocked. Use dn.storage.',
			'Line 5: sessionStorage is blocked. Use dn.storage.',
			'Line 6: Cookies are blocked. Use dn.storage.',
			'Line 7: window.top is out of reach. Use dn.open for app pages.',
			'Line 7: window.parent is out of reach. Use dn.open for app pages.',
			'Line 8: alert(), confirm() and prompt() are blocked. Draw the message in the card.'
		]);
	});

	it('leaves the dn calls and look-alike names alone', () => {
		const code = [
			"const feed = await dn.feed('living-room-amp');",
			'await dn.storage.set("last", Date.now());',
			'const prefetchCovers = () => card.alert(1);',
			'dn.open("/library");'
		].join('\n');
		expect(lintCardCode(code)).toEqual([]);
	});
});
