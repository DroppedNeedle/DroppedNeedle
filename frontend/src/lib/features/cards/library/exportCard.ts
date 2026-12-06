// A card as a file: `.dncard.html` for a Code card, `.dncard.json` for a
// Studio card, written by the server with no ids or secrets in it. Saved
// as a download, or put on the clipboard.
import { saveBlob } from '$lib/utils/blobDownload';
import { copyText } from '../make/clipboard';
import { exportCard } from '../queries/cards.svelte';

/** Saves the card's file; answers its name. */
export async function downloadCardFile(cardId: string): Promise<string> {
	const file = await exportCard(cardId);
	saveBlob(new Blob([file.content], { type: file.media_type }), file.filename);
	return file.filename;
}

/** Puts the card's file on the clipboard; false when the browser gives no clipboard. */
export async function copyCardFile(cardId: string): Promise<boolean> {
	const file = await exportCard(cardId);
	return copyText(file.content);
}
