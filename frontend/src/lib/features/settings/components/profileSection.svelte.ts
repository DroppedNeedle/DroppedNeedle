// A Profile section as a page of folded rows. It has no page save: a choice
// saves at once, and what a person types has its own Save in its row. Each
// draft made in a row, a settings form or one hooked with `guardUnsaved`,
// marks the row while it is unsaved.
import { SvelteSet } from 'svelte/reactivity';

import { hostSettingsSections } from '$lib/ui/settingsSection.svelte';
import {
	PROFILE_BLOCKS,
	type BlockId,
	type ProfileBlockId,
	type ProfileSectionId
} from '../state/settingsPages';
import { profileBlockIcon, profileBlockTitle } from './profileSearch';
import { createFolds, currentRow, provideRowsPage, type RowsPage } from './rowsPage.svelte';

/** Call while the section's component initialises, before it makes any form. */
export function createProfileSection(sectionId: ProfileSectionId): RowsPage {
	const drafts = new SvelteSet<{ draft: { readonly dirty: boolean }; home: BlockId | undefined }>();
	hostSettingsSections({
		watch(draft) {
			const entry = { draft, home: currentRow() };
			drafts.add(entry);
			return () => drafts.delete(entry);
		}
	});
	const { folds } = createFolds({
		blocks: (Object.keys(PROFILE_BLOCKS) as ProfileBlockId[]).filter(
			(block) => PROFILE_BLOCKS[block] === sectionId
		),
		open: [],
		title: (block) => profileBlockTitle(block as ProfileBlockId),
		icon: (block) => profileBlockIcon(block as ProfileBlockId),
		isChanged: (row) => [...drafts].some(({ draft, home }) => home === row && draft.dirty)
	});
	provideRowsPage(folds);
	return folds;
}
