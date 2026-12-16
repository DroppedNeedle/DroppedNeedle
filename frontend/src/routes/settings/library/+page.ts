import { withBasePath } from '$lib/utils/basePath';
import { redirect } from '@sveltejs/kit';
import type { PageLoad } from './$types';
import { settingsPageHref } from '$lib/features/settings/state/settingsPages';

// Library settings moved into the consolidated Settings → Library tab.
export const load: PageLoad = async ({ parent }) => {
	const { user } = await parent();
	if (user?.role !== 'admin') {
		throw redirect(302, withBasePath('/profile'));
	}
	throw redirect(307, settingsPageHref('library'));
};
