// Copying text for a person to paste elsewhere. Answers false when the
// browser gives the page no clipboard, so the caller can say how to copy
// it by hand.
export async function copyText(text: string): Promise<boolean> {
	const writeText = navigator.clipboard?.writeText;
	if (!writeText) return false;
	try {
		await writeText.call(navigator.clipboard, text);
		return true;
	} catch {
		return false;
	}
}

/** The clipboard's text, or null when the browser does not hand it over. */
export async function readClipboard(): Promise<string | null> {
	const readText = navigator.clipboard?.readText;
	if (!readText) return null;
	try {
		return await readText.call(navigator.clipboard);
	} catch {
		return null;
	}
}
