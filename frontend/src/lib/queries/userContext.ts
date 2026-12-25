import { authStore } from '$lib/stores/authStore.svelte';

export interface UserMutationContext {
	readonly userId: string | undefined;
}

/** Capture the active user id synchronously at mutation start (`onMutate`). */
export function captureUserContext(): UserMutationContext {
	return { userId: authStore.user?.id };
}

/**
 * True iff a signed-in user started the mutation AND that exact same user
 * is still signed in. False when signed out at start, logged out, or switched.
 */
export function isSameUser(
	context: Pick<UserMutationContext, 'userId'> | string | null | undefined
): boolean {
	const userId = typeof context === 'object' && context !== null ? context.userId : context;
	return Boolean(userId) && authStore.user?.id === userId;
}
