import { authStore } from '$lib/stores/authStore.svelte';
import { toastStore } from '$lib/stores/toast';
import { isOthersHaveIt } from '$lib/api/errors';
import type { AlbumView } from '$lib/features/library/queries/types';
import { createSetAlbumGroupingLockMutation } from '$lib/features/library/queries/LibraryCatalogMutations.svelte';
import {
	createAcquireEditionMutation,
	createChooseAlbumEditionMutation,
	createConfirmAlbumEditionMutation,
	createHandBackAlbumEditionMutation,
	createLeaveAlbumUnmanagedMutation,
	createMatchEditionFileMutation,
	createRemoveEditionExtrasMutation,
	createSealCustomEditionMutation,
	createUndoAlbumEditionMutation,
	createUnmatchEditionFileMutation,
	type EditionChoice,
	type EditionPlan,
	type EditionStatus
} from '$lib/features/library/queries/EditionQueries.svelte';
import { createPutBackRemovalMutation } from '$lib/features/library-management/queries/RemovalQueries.svelte';
import { createEditionCopyChoice } from './editionCopyChoice.svelte';
import type { TracksOutcome } from './EditionTracks.svelte';
import {
	USED_ANYWAY,
	editionName,
	failureRefusal,
	failureSentence,
	trulyMissing
} from './editionCopy';

export interface ChosenEdition {
	name: string;
	release: string;
	choice: EditionChoice;
	gaps: { missing: number; versions: number };
}

interface EditionCopyActionsDeps {
	userId: () => string | undefined;
	copyId: () => string;
	copy: () => AlbumView | undefined;
	album: () => { id: string; row_revision: number } | undefined;
	refetchAlbum: () => Promise<unknown>;
	group: () => string;
	groupMbid: () => string;
	status: () => EditionStatus | null;
	selected: () => string | null;
	selectedPlan: () => EditionPlan | undefined;
	lastRemoval: () => { id: string } | null;
	onUseLocalTags: () => (() => Promise<void> | void) | undefined;
	onsettled: () => (() => void) | undefined;
	setView: (next: 'compare' | 'next' | 'handedBack') => void;
	setStep: (next: 'list' | 'detail') => void;
	adoptJoinedCopy: (survivorId: string) => void;
	resetInit: () => void;
}

class EditionCopyActions {
	#deps: EditionCopyActionsDeps;

	chosen = $state<ChosenEdition | null>(null);
	movedTo = $state<string | null>(null);
	actionError = $state<string | null>(null);
	noneRight = $state<{ done: string | null; error: string | null }>({
		done: null,
		error: null
	});
	tracks = $state<TracksOutcome | null>(null);
	// The extras someone else has too, for an admin to remove for everyone.
	everyonesExtras = $state<string[]>([]);
	confirmEveryone = $state(false);

	#choose = createChooseAlbumEditionMutation();
	#confirm = createConfirmAlbumEditionMutation();
	#handBack = createHandBackAlbumEditionMutation();
	#undo = createUndoAlbumEditionMutation();
	#removeExtras = createRemoveEditionExtrasMutation();
	#putBackFiles = createPutBackRemovalMutation();
	#acquire = createAcquireEditionMutation();
	#sealCustom = createSealCustomEditionMutation();
	#leaveUnmanaged = createLeaveAlbumUnmanagedMutation();
	#matchFile = createMatchEditionFileMutation();
	#unmatchFile = createUnmatchEditionFileMutation();
	#setGroupingLock = createSetAlbumGroupingLockMutation({ silent: true });
	// "Make your copy this edition", for an edition that is not the current one.
	// Without a download source the download is held until one is saved.
	#copyChoice = createEditionCopyChoice();

	constructor(deps: EditionCopyActionsDeps) {
		this.#deps = deps;
	}

	get getMissing(): boolean {
		return this.#copyChoice.value.getMissing;
	}
	set getMissing(next: boolean) {
		this.#copyChoice.set({ ...this.#copyChoice.value, getMissing: next });
	}

	get replaceVersions(): boolean {
		return this.#copyChoice.value.replaceVersions;
	}
	set replaceVersions(next: boolean) {
		this.#copyChoice.set({ ...this.#copyChoice.value, replaceVersions: next });
	}

	get tracksGroup(): string {
		return this.chosen?.choice.release_group_mbid ?? this.#deps.group();
	}

	get confirming(): boolean {
		return this.#confirm.isPending;
	}
	get choosing(): boolean {
		return this.#choose.isPending;
	}
	get handingBack(): boolean {
		return this.#handBack.isPending;
	}
	get undoing(): boolean {
		return this.#undo.isPending;
	}
	get lockingGrouping(): boolean {
		return this.#setGroupingLock.isPending;
	}
	get removingExtras(): boolean {
		return this.#removeExtras.isPending;
	}

	resetAll(): void {
		this.chosen = null;
		this.movedTo = null;
		this.actionError = null;
		this.noneRight = { done: null, error: null };
		this.tracks = null;
		this.confirmEveryone = false;
		this.everyonesExtras = [];
	}

	resetForCopyChange(): void {
		this.chosen = null;
		this.actionError = null;
		this.noneRight = { done: null, error: null };
		this.tracks = null;
		this.confirmEveryone = false;
		this.everyonesExtras = [];
	}

	clearActionError(): void {
		this.actionError = null;
	}

	// Who acts, and the edition revision the sheet shows: a change made
	// since is refused rather than overwritten.
	#guarded(): { userId: string | null | undefined; identityRevision: number } {
		return {
			userId: this.#deps.userId(),
			identityRevision: this.#deps.status()?.identity_revision ?? 0
		};
	}

	toggleGroupingLock = async (locked: boolean): Promise<void> => {
		const album = this.#deps.album();
		if (!album) return;
		this.actionError = null;
		try {
			await this.#setGroupingLock.mutateAsync({
				albumId: album.id,
				locked,
				expectedAlbumRevision: album.row_revision
			});
			await this.#deps.refetchAlbum();
			toastStore.show({
				message: locked
					? 'Track grouping locked. Rescans will keep these tracks together.'
					: 'Track grouping unlocked.',
				type: 'success'
			});
		} catch (error) {
			this.actionError = failureSentence(error, "Couldn't update track grouping lock.");
			toastStore.fromError(error, "Couldn't update track grouping lock.", {
				message: failureRefusal(error)
			});
			void this.#deps.refetchAlbum();
		}
	};

	handleUseLocalTags = async (): Promise<void> => {
		const useLocalTags = this.#deps.onUseLocalTags();
		if (!useLocalTags) return;
		this.actionError = null;
		try {
			await useLocalTags();
		} catch (error) {
			this.actionError = failureSentence(error, "Couldn't switch this album to local tags.");
		}
	};

	// "Use anyway": an edition none of the files fit becomes the album's,
	// with no file on it and nothing fetched. The sheet stays on it, where
	// each file is matched to its track by hand.
	useAnyway = async (): Promise<void> => {
		const release = this.#deps.selected();
		if (!release) return;
		this.actionError = null;
		const groupMbid = this.#deps.groupMbid();
		try {
			const choice = await this.#choose.mutateAsync({
				userId: this.#deps.userId(),
				localId: this.#deps.copyId(),
				rgMbid: this.#deps.group() || undefined,
				releaseMbid: release,
				identityRevision: this.#deps.status()?.identity_revision ?? 0,
				useAnyway: true
			});
			if (groupMbid && choice.release_group_mbid !== groupMbid) {
				this.movedTo = choice.release_group_mbid;
			}
			toastStore.show({ message: USED_ANYWAY, type: 'success' });
		} catch (error) {
			this.actionError = failureSentence(error, "This edition couldn't be chosen.");
		}
	};

	// One download for the album's missing tracks (and, with
	// `replaceVersions`, this edition's version of the tracks the files
	// hold in another one), checked against its edition. A refusal leaves
	// the choice as it is.
	acquireTracks = async (replace: boolean): Promise<void> => {
		const albumGroup = this.tracksGroup;
		if (!albumGroup) return;
		this.tracks = { pending: true, message: null, error: null, replaceVersions: replace };
		try {
			const answer = await this.#acquire.mutateAsync({
				mbid: albumGroup,
				copyId: this.#deps.copyId(),
				replaceVersions: replace
			});
			this.tracks = {
				pending: false,
				message: answer.message,
				error: null,
				replaceVersions: replace
			};
		} catch (error) {
			this.tracks = {
				pending: false,
				message: null,
				error: failureSentence(error, "The missing tracks couldn't be requested."),
				replaceVersions: replace
			};
		}
	};

	useEdition = async (): Promise<void> => {
		const release = this.#deps.selected();
		if (!release) return;
		this.actionError = null;
		const plan = this.#deps.selectedPlan();
		const name = plan ? editionName(plan.edition) : 'the edition you chose';
		const gaps = {
			missing: plan ? trulyMissing(plan) : 0,
			versions: plan?.other_version_count ?? 0
		};
		// The download always asks for the missing tracks, so the
		// replacements need it on when there are any.
		const fetchTracks =
			(this.getMissing && gaps.missing > 0) ||
			(this.replaceVersions && gaps.versions > 0 && (this.getMissing || gaps.missing === 0));
		const replace = this.replaceVersions;
		const copyId = this.#deps.copyId();
		const groupMbid = this.#deps.groupMbid();
		try {
			const choice = await this.#choose.mutateAsync({
				userId: this.#deps.userId(),
				localId: copyId,
				rgMbid: this.#deps.group() || undefined,
				releaseMbid: release,
				identityRevision: this.#deps.status()?.identity_revision ?? 0
			});
			const joinedInto = choice.album_id !== copyId ? choice.album_id : null;
			if (joinedInto) {
				this.#deps.adoptJoinedCopy(joinedInto);
			}
			this.chosen = { name, release, choice, gaps };
			this.tracks = null;
			if (groupMbid && choice.release_group_mbid !== groupMbid) {
				this.movedTo = choice.release_group_mbid;
			}
			this.#deps.setView('next');
			this.#deps.setStep('detail');
			this.#deps.onsettled()?.();
		} catch (error) {
			this.actionError = failureSentence(error, "This edition couldn't be chosen.");
			return;
		}
		if (fetchTracks) void this.acquireTracks(replace);
	};

	keepEdition = async (): Promise<void> => {
		this.actionError = null;
		const copyId = this.#deps.copyId();
		try {
			const confirmed = await this.#confirm.mutateAsync({
				...this.#guarded(),
				localId: copyId,
				rgMbid: this.#deps.group() || undefined
			});
			const joined = confirmed.album_id !== copyId;
			if (joined) {
				this.#deps.adoptJoinedCopy(confirmed.album_id);
			}
			toastStore.show({
				message: joined
					? `Confirmed ${this.#deps.copy()?.title ?? 'this album'} and joined with your other copy.`
					: `Confirmed ${this.#deps.copy()?.title ?? 'this album'}.`,
				type: 'success'
			});
			this.#deps.onsettled()?.();
		} catch (error) {
			this.actionError = failureSentence(error, "This edition couldn't be kept.");
		}
	};

	letChoose = async (): Promise<void> => {
		this.actionError = null;
		try {
			await this.#handBack.mutateAsync({
				...this.#guarded(),
				localId: this.#deps.copyId(),
				rgMbid: this.#deps.group() || undefined
			});
			this.#deps.setView('handedBack');
			this.#deps.setStep('detail');
		} catch (error) {
			this.actionError = failureSentence(error, "DroppedNeedle couldn't look again.");
			this.#deps.setStep('detail');
		}
	};

	undoChange = async (): Promise<void> => {
		this.actionError = null;
		try {
			await this.#undo.mutateAsync({
				...this.#guarded(),
				localId: this.#deps.copyId(),
				rgMbid: this.#deps.group() || undefined
			});
			this.chosen = null;
			this.movedTo = null;
			this.#deps.setView('compare');
			this.#deps.resetInit();
			this.noneRight = { done: null, error: null };
		} catch (error) {
			this.actionError = failureSentence(error, "The change couldn't be undone.");
			this.#deps.setStep('detail');
		}
	};

	moveExtras = async (trackIds: string[], forEveryone = false): Promise<void> => {
		this.actionError = null;
		try {
			await this.#removeExtras.mutateAsync({
				localId: this.#deps.copyId(),
				trackIds,
				identityRevision: this.#deps.selectedPlan()?.identity_revision ?? 0,
				forEveryone
			});
		} catch (error) {
			if (isOthersHaveIt(error) && authStore.isAdmin) {
				this.everyonesExtras = trackIds;
				this.confirmEveryone = true;
				return;
			}
			const message = failureSentence(error, "The files couldn't be moved.");
			if (forEveryone) {
				throw new Error(message, { cause: error });
			}
			this.actionError = message;
		}
	};

	// A file matched to an edition track by hand, and its undo. A refusal
	// rejects, so the compare table shows it on the file's row.
	matchTrack = async (
		trackId: string,
		releaseTrackMbid: string,
		identityRevision: number
	): Promise<number> => {
		const answer = await this.#matchFile.mutateAsync({
			localId: this.#deps.copyId(),
			trackId,
			releaseTrackMbid,
			identityRevision
		});
		return answer.identity_revision;
	};

	unmatchTrack = async (trackId: string): Promise<void> => {
		await this.#unmatchFile.mutateAsync({
			localId: this.#deps.copyId(),
			trackId,
			identityRevision: this.#deps.selectedPlan()?.identity_revision ?? 0
		});
	};

	putBack = async (): Promise<void> => {
		const lastRemoval = this.#deps.lastRemoval();
		if (!lastRemoval) return;
		this.actionError = null;
		try {
			const answer = await this.#putBackFiles.mutateAsync({
				albumId: this.#deps.copyId(),
				removalId: lastRemoval.id,
				releaseGroupMbid: this.#deps.group() || null
			});
			if (answer.missing.length > 0) {
				this.actionError = `Not in the recycle bin as it was, so not put back: ${answer.missing.join(', ')}`;
			}
		} catch (error) {
			this.actionError = failureSentence(error, "The files couldn't be put back.");
		}
	};

	keepOwnTrackList = async (): Promise<void> => {
		const release = this.#deps.selected();
		const status = this.#deps.status();
		if (!release || !status) return;
		this.noneRight = { done: null, error: null };
		try {
			await this.#sealCustom.mutateAsync({
				userId: this.#deps.userId(),
				localId: this.#deps.copyId(),
				rgMbid: this.#deps.group() || undefined,
				releaseMbid: release,
				identityRevision: status.identity_revision
			});
			this.noneRight = { done: 'Your own track list is the edition now.', error: null };
		} catch (error) {
			this.noneRight = {
				done: null,
				error: failureSentence(error, "Your track list couldn't be kept.")
			};
		}
	};

	leaveAlone = async (): Promise<void> => {
		const status = this.#deps.status();
		if (!status) return;
		this.noneRight = { done: null, error: null };
		try {
			await this.#leaveUnmanaged.mutateAsync({
				userId: this.#deps.userId(),
				localId: this.#deps.copyId(),
				rgMbid: this.#deps.group() || undefined,
				identityRevision: status.identity_revision
			});
			this.noneRight = { done: 'This album is left unmanaged now.', error: null };
		} catch (error) {
			this.noneRight = {
				done: null,
				error: failureSentence(error, "The album couldn't be left unmanaged.")
			};
		}
	};
}

/**
 * Cohesive Svelte 5 controller for all local-copy edition mutations.
 * Must be called synchronously at top level of component `<script>`.
 */
export function createEditionCopyActions(deps: EditionCopyActionsDeps): EditionCopyActions {
	return new EditionCopyActions(deps);
}
