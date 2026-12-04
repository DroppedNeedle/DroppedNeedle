import { withBasePath } from '$lib/utils/basePath';

// Leaves the app for a fresh load of an in-app path: stylesheets, stores and
// memory start over, as on a first visit. Specs mock this module, since browser
// mode cannot stub `location`.
export function loadPage(path: string): void {
	window.location.href = withBasePath(path);
}
