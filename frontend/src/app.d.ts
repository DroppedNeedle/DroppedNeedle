declare global {
	namespace App {
		interface Error {
			message: string;
			/** Set when the page failed because of the server or the network, not the page. */
			kind?: 'busy' | 'unreachable';
		}
		interface PageState {
			/** A Settings page opened from the phone's list, so Back returns to it. */
			fromSettingsList?: boolean;
		}
	}
}

export {};
