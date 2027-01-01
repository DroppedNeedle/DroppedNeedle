import { api } from '$lib/api/client';
import { v3 } from '$lib/api/v3/endpoint';
import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { applyEffects, createAppMutation, libraryPlacesChanged } from '$lib/queries/effects';

/** Add exact local holdings only; missing songs never create acquisition requests. */
export const createAddLabelAlbumsMutation = () =>
	createAppMutation(() => ({
		mutationFn: async (vars: { albumIds: string[]; userId: string; labelId: string }) => {
			let added = 0;
			let waiting = 0;
			for (let offset = 0; offset < vars.albumIds.length; offset += 100) {
				if (authStore.user?.id !== vars.userId)
					throw new Error('Account changed; the remaining albums were not added.');
				const result = await api.v3.POST(v3('/api/v3/me/library/albums/held'), {
					album_ids: vars.albumIds.slice(offset, offset + 100)
				});
				added += result.added;
				waiting += result.waiting;
			}
			return { added, waiting };
		},
		onSuccess: (result) =>
			toastStore.show({
				message: `${result.added} albums added; ${result.waiting} waiting for approval.`,
				type: 'success'
			}),
		onError: async (error, vars) => {
			toastStore.fromError(
				error,
				'Could not finish adding albums. Completed batches remain added; you can safely retry.'
			);
			await applyEffects(libraryPlacesChanged(vars.userId));
		},
		effects: (_data, vars) => [libraryPlacesChanged(vars.userId)]
	}));
