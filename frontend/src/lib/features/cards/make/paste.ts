// What a paste from a coding agent becomes: the one HTML file inside it,
// with the markdown fences and the chatter around them left out, and a
// quick look at the code for the browser features the card's frame blocks,
// each with the dn call to use instead.

/** The file a paste held, and how many lines of text around it were left out. */
export type PasteResult =
	{ ok: true; html: string; leftOut: number } | { ok: false; message: string };

/** One line the linter flags, counted from 1. */
export interface LintProblem {
	line: number;
	message: string;
}

const FENCE = /^\s*(`{3,}|~{3,})\s*([\w.+-]*)\s*$/;
const HTML_START =
	/<(?:!doctype|html|head|body|script|style|div|section|main|article|svg|template|link|meta|p|h[1-6]|span|button|ul|ol|figure|header|footer|nav|canvas)\b|<!--/i;

function nonBlank(lines: readonly string[]): number {
	return lines.filter((line) => line.trim().length > 0).length;
}

interface Block {
	start: number;
	end: number;
	lang: string;
	body: string[];
}

function fencedBlocks(lines: readonly string[]): Block[] {
	const blocks: Block[] = [];
	let open: { start: number; fence: string; lang: string } | null = null;
	for (let i = 0; i < lines.length; i++) {
		const match = FENCE.exec(lines[i] ?? '');
		if (!match) continue;
		const fence = match[1] ?? '';
		if (!open) {
			open = { start: i, fence, lang: (match[2] ?? '').toLowerCase() };
		} else if (fence[0] === open.fence[0] && fence.length >= open.fence.length && !match[2]) {
			blocks.push({
				start: open.start,
				end: i,
				lang: open.lang,
				body: lines.slice(open.start + 1, i)
			});
			open = null;
		}
	}
	// an agent cut off mid-file: the fence never closed
	if (open) {
		blocks.push({
			start: open.start,
			end: lines.length,
			lang: open.lang,
			body: lines.slice(open.start + 1)
		});
	}
	return blocks;
}

function looksLikeCard(text: string): boolean {
	return /id\s*=\s*["']?dn-(?:card|block)/i.test(text);
}

/**
 * Finds the card in a paste. A fenced block wins: the one holding the
 * manifest, else the longest HTML one. Without fences, the HTML runs from
 * the first line that opens a tag to the last that closes one. A paste
 * with no HTML at all is refused.
 */
export function extractCardHtml(raw: string): PasteResult {
	const text = raw.replace(/^\uFEFF/, '').replace(/\r\n?/g, '\n');
	if (text.trim().length === 0) return { ok: false, message: 'The paste is empty.' };
	const lines = text.split('\n');

	const blocks = fencedBlocks(lines).filter((block) => block.body.join('').trim().length > 0);
	if (blocks.length > 0) {
		const pick =
			blocks.find((block) => looksLikeCard(block.body.join('\n'))) ??
			[...blocks]
				.filter((block) => block.lang === 'html' || HTML_START.test(block.body.join('\n')))
				.sort((a, b) => b.body.length - a.body.length)[0];
		if (pick) {
			const outside = [...lines.slice(0, pick.start), ...lines.slice(pick.end + 1)].filter(
				(line) => !FENCE.test(line)
			);
			return { ok: true, html: trimBlank(pick.body).join('\n'), leftOut: nonBlank(outside) };
		}
	}

	const first = lines.findIndex((line) => line.trimStart().startsWith('<'));
	if (first === -1) return { ok: false, message: 'The paste has no HTML in it.' };
	let last = lines.length - 1;
	while (last > first && !/>\s*$/.test(lines[last] ?? '')) last -= 1;
	return {
		ok: true,
		html: trimBlank(lines.slice(first, last + 1)).join('\n'),
		leftOut: nonBlank(lines.slice(0, first)) + nonBlank(lines.slice(last + 1))
	};
}

function trimBlank(lines: readonly string[]): string[] {
	let start = 0;
	let end = lines.length;
	while (start < end && (lines[start] ?? '').trim() === '') start += 1;
	while (end > start && (lines[end - 1] ?? '').trim() === '') end -= 1;
	return lines.slice(start, end);
}

/** The status line after a paste was taken. */
export function pastedLine(leftOut: number, replaced = false): string {
	const verb = replaced ? 'Replaced the code from your paste' : 'Took the HTML from your paste';
	if (leftOut === 0) return `${verb}.`;
	return `${verb} (${leftOut} ${leftOut === 1 ? 'line' : 'lines'} of text around it left out).`;
}

const RULES: readonly { test: RegExp; message: string }[] = [
	{ test: /\bfetch\s*\(/, message: 'fetch() is blocked. Use dn.feed or dn.plugin.' },
	{ test: /\bXMLHttpRequest\b/, message: 'XMLHttpRequest is blocked. Use dn.feed or dn.plugin.' },
	{ test: /\bWebSocket\b/, message: 'WebSocket is blocked. Use dn.feed or dn.plugin.' },
	{ test: /\blocalStorage\b/, message: 'localStorage is blocked. Use dn.storage.' },
	{ test: /\bsessionStorage\b/, message: 'sessionStorage is blocked. Use dn.storage.' },
	{ test: /\bdocument\.cookie\b/, message: 'Cookies are blocked. Use dn.storage.' },
	{ test: /\bwindow\.top\b/, message: 'window.top is out of reach. Use dn.open for app pages.' },
	{
		test: /\bwindow\.parent\b/,
		message: 'window.parent is out of reach. Use dn.open for app pages.'
	},
	{
		test: /(?:\bwindow\.|(?<![\w$.]))(?:alert|confirm|prompt)\s*\(/,
		message: 'alert(), confirm() and prompt() are blocked. Draw the message in the card.'
	}
];

/**
 * Flags the browser features the frame blocks, line by line. A paste is
 * still taken with them: the card runs, and those calls fail in it.
 */
export function lintCardCode(html: string): LintProblem[] {
	const problems: LintProblem[] = [];
	const lines = html.split('\n');
	for (let i = 0; i < lines.length; i++) {
		const line = lines[i] ?? '';
		for (const rule of RULES) {
			if (rule.test.test(line)) problems.push({ line: i + 1, message: rule.message });
		}
	}
	return problems;
}

/** "Line 12: fetch() is blocked. Use dn.feed or dn.plugin." */
export function lintLine(problem: LintProblem): string {
	return `Line ${problem.line}: ${problem.message}`;
}

/** The card's size in bytes, as the server counts it. */
export function cardBytes(html: string): number {
	return new TextEncoder().encode(html).length;
}

export const CARD_MAX_BYTES = 65_536;

/** "14.2 / 64 KB". */
export function sizeReadout(bytes: number): string {
	return `${(bytes / 1024).toFixed(1)} / 64 KB`;
}
