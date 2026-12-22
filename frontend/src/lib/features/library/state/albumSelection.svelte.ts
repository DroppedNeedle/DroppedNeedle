import { SvelteMap, SvelteSet } from 'svelte/reactivity';

export interface PickedAlbum {
	id: string;
	title: string;
	artist: string;
}

/**
 * Reactive album selection state supporting individual picks, Shift+click ranges,
 * and filter-wide "Select all" with unticked exceptions.
 */
export class AlbumSelection {
	readonly picked = new SvelteMap<string, PickedAlbum>();
	readonly excluded = new SvelteSet<string>();
	allMatching = $state(false);
	lastIndex = $state<number | null>(null);

	isSelected(id: string): boolean {
		return this.allMatching ? !this.excluded.has(id) : this.picked.has(id);
	}

	count(selectableTotal: number): number {
		if (this.allMatching) {
			return Math.max(0, selectableTotal - this.excluded.size);
		}
		return this.picked.size;
	}

	statusText(selectableTotal: number): string | undefined {
		const count = this.count(selectableTotal);
		if (count === 0 || !this.allMatching) return undefined;
		return this.excluded.size === 0
			? `All ${selectableTotal.toLocaleString()} selected`
			: `${count.toLocaleString()} of ${selectableTotal.toLocaleString()} selected`;
	}

	/**
	 * Toggle `album` at `index`. When `shiftKey` is held and a prior `lastIndex`
	 * exists, applies `on` to every loaded selectable album between `lastIndex`
	 * and `index` inclusive (`rangeLookup` returns `undefined` for unloaded or
	 * non-selectable slots). Unticking the last remaining album in `allMatching`
	 * mode resets `allMatching` cleanly so a subsequent pick starts fresh.
	 */
	toggle(
		album: PickedAlbum,
		index: number,
		on: boolean,
		shiftKey: boolean,
		selectableTotal: number,
		rangeLookup?: (idx: number) => PickedAlbum | undefined
	): void {
		const applyOne = (target: PickedAlbum) => {
			if (this.allMatching) {
				if (on) {
					this.excluded.delete(target.id);
				} else {
					this.excluded.add(target.id);
				}
			} else if (on) {
				this.picked.set(target.id, target);
			} else {
				this.picked.delete(target.id);
			}
		};

		if (shiftKey && this.lastIndex !== null && rangeLookup) {
			const start = Math.min(this.lastIndex, index);
			const end = Math.max(this.lastIndex, index);
			for (let i = start; i <= end; i += 1) {
				const item = i === index ? album : rangeLookup(i);
				if (item) applyOne(item);
			}
		} else {
			applyOne(album);
		}
		if (this.allMatching && this.excluded.size >= selectableTotal) {
			this.allMatching = false;
			this.excluded.clear();
		}
		this.lastIndex = index;
	}

	selectAll(): void {
		this.allMatching = true;
		this.picked.clear();
		this.excluded.clear();
		this.lastIndex = null;
	}

	clear(): void {
		this.allMatching = false;
		this.picked.clear();
		this.excluded.clear();
		this.lastIndex = null;
	}

	/** Drop an active all-matching selection when the underlying filter changes. */
	resetMatching(): void {
		if (this.allMatching) {
			this.allMatching = false;
			this.excluded.clear();
		}
		this.lastIndex = null;
	}
}
