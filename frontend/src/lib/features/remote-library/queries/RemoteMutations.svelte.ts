import { v3 } from '$lib/api/v3/endpoint';
import { api } from '$lib/api/client';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';

import type { RemoteFolderSave } from './types';
import {
	albumMatchesChanged,
	anyLibraryChanged,
	createAppMutation,
	remoteSourceChanged
} from '$lib/queries/effects';

function sameUser(contextUserId: string | null | undefined): boolean {
	return !!contextUserId && authStore.user?.id === contextUserId;
}

export const createSaveRemoteFoldersMutation = () =>
	createAppMutation(() => ({
		mutationFn: (vars: RemoteFolderSave) =>
			api.v3.PUT(v3('/api/v3/remotes/navidrome/folders'), vars),
		onMutate: () => ({ userId: authStore.user?.id }),
		onSuccess: (_data, _vars, context) => {
			if (!sameUser(context.userId)) return;
			toastStore.show({ message: 'Music folder scope saved', type: 'success' });
		},
		// a folder-scope change reshapes every navidrome read: drop the
		// album source matches, sweep the whole adapter prefix, and bust
		// the unified catalog built on top of it
		effects: (_data, _vars, context) =>
			sameUser(context.userId)
				? [
						albumMatchesChanged(context.userId),
						remoteSourceChanged(context.userId, 'navidrome'),
						anyLibraryChanged()
					]
				: [],
		errorFallback: 'Could not save the folder scope'
	}));
