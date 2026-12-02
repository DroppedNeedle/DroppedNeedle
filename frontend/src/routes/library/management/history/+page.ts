import { withBasePath } from '$lib/utils/basePath';
import { redirect } from '@sveltejs/kit';
import type { PageLoad } from './$types';

export const load: PageLoad = async ({ parent }) => {
	await parent();
	throw redirect(307, withBasePath('/library/management?tab=activity'));
};
