// Filing by drag on the Playlists page: a playlist or folder row is a drag
// source, and a folder row or breadcrumb step takes the drop. The page keeps
// what is being dragged, since a drag's data can't be read until the drop.
// A mouse drags; keyboard and touch keep the rows' menus.
import type { Attachment } from 'svelte/attachments';

/** The drag type, so nothing else dropped on a folder counts. */
const FILING = 'application/x-droppedneedle-filing';

/** Makes the element a drag source; `start` and `end` bracket the drag. */
export function filingSource(start: () => void, end: () => void): Attachment<HTMLElement> {
	return (node) => {
		node.draggable = true;
		const onstart = (event: DragEvent) => {
			if (!event.dataTransfer) return;
			event.dataTransfer.setData(FILING, '');
			event.dataTransfer.effectAllowed = 'move';
			start();
		};
		node.addEventListener('dragstart', onstart);
		node.addEventListener('dragend', end);
		return () => {
			node.draggable = false;
			node.removeEventListener('dragstart', onstart);
			node.removeEventListener('dragend', end);
		};
	};
}

/**
 * Makes the element a drop target while `accepts()` holds for what is being
 * dragged, marking it `data-drop-over` while a drop would land there.
 */
export function filingTarget(accepts: () => boolean, drop: () => void): Attachment<HTMLElement> {
	return (node) => {
		const takes = (event: DragEvent) =>
			Boolean(event.dataTransfer?.types.includes(FILING)) && accepts();
		const clear = () => {
			delete node.dataset.dropOver;
		};
		const enter = (event: DragEvent) => {
			if (takes(event)) event.preventDefault();
		};
		const over = (event: DragEvent) => {
			if (!takes(event)) {
				clear();
				return;
			}
			event.preventDefault();
			if (event.dataTransfer) event.dataTransfer.dropEffect = 'move';
			node.dataset.dropOver = '';
		};
		const leave = (event: DragEvent) => {
			// Moving onto a child element is still over the target.
			if (event.relatedTarget instanceof Node && node.contains(event.relatedTarget)) return;
			clear();
		};
		const ondrop = (event: DragEvent) => {
			clear();
			if (!takes(event)) return;
			event.preventDefault();
			drop();
		};
		node.addEventListener('dragenter', enter);
		node.addEventListener('dragover', over);
		node.addEventListener('dragleave', leave);
		node.addEventListener('drop', ondrop);
		window.addEventListener('dragend', clear);
		return () => {
			clear();
			node.removeEventListener('dragenter', enter);
			node.removeEventListener('dragover', over);
			node.removeEventListener('dragleave', leave);
			node.removeEventListener('drop', ondrop);
			window.removeEventListener('dragend', clear);
		};
	};
}
