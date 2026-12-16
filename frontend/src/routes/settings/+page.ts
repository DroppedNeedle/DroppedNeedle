import { withBasePath } from '$lib/utils/basePath';
import { profilePathFor } from '$lib/features/settings/state/settingsPages';
import { redirect } from '@sveltejs/kit';
import type { PageLoad } from './$types';

// Settings is an admin's. Anyone else, and an old Discover or Sidebar link,
// goes to Profile before the page draws or reads anything; an old Home link
// goes to Home.
export const load: PageLoad = async ({ parent, url }) => {
	const { user } = await parent();
	const tab = url.searchParams.get('tab');
	// Home's layout is arranged on Home now.
	if (tab === 'home') throw redirect(302, withBasePath('/?customise=1'));
	const elsewhere = profilePathFor(tab);
	if (elsewhere) throw redirect(302, withBasePath(elsewhere));
	if (user?.role !== 'admin') throw redirect(302, withBasePath('/profile'));
};
