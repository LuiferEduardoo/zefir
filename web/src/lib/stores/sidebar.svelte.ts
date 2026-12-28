// Whether the sidebar is collapsed to icons on wide screens: a per-browser
// preference. Read when the module loads, so the first paint already has the
// right width.

const KEY = 'zefir.sidebar';
const COLLAPSED = 'collapsed';

function read(): boolean {
	try {
		return localStorage.getItem(KEY) === COLLAPSED;
	} catch {
		return false;
	}
}

class Sidebar {
	collapsed = $state(read());

	toggle(): void {
		this.collapsed = !this.collapsed;
		try {
			if (this.collapsed) localStorage.setItem(KEY, COLLAPSED);
			else localStorage.removeItem(KEY);
		} catch {
			// Storage unavailable (private mode): the choice lasts for this page only.
		}
	}
}

export const sidebar = new Sidebar();
