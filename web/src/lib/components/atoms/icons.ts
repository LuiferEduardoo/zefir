// A small inline icon set for the sidebar: 24×24 stroke paths drawn for
// Zefir (no icon library). Each icon is one or more SVG path `d` strings,
// drawn with `currentColor`, so they follow the text color in both themes.

export const ICONS = {
	home: ['M3 11.5 12 4l9 7.5', 'M5.5 9.8V20h13V9.8', 'M10 20v-5.5h4V20'],
	server: ['M4 4h16v6H4z', 'M4 14h16v6H4z', 'M8 7h.01', 'M8 17h.01'],
	folder: ['M3 6.5A1.5 1.5 0 0 1 4.5 5H9l2 2.5h8.5A1.5 1.5 0 0 1 21 9v9.5a1.5 1.5 0 0 1-1.5 1.5h-15A1.5 1.5 0 0 1 3 18.5z'],
	rocket: [
		'M12 15.5 8.5 12C10 7 13.5 4 20 4c0 6.5-3 10-8 11.5z',
		'M8.5 12H5l2.5-3.5H11',
		'M12 15.5V19l3.5-2.5V13',
		'M6 18c-1 1-1.5 2.5-1.5 2.5S6 20 7 19'
	],
	chart: ['M4 4v16h16', 'M7.5 15l3.5-4 3 2.5L19 8'],
	gauge: ['M4.5 17a8.5 8.5 0 1 1 15 0', 'M12 13.5 15.5 9', 'M12 13.5h.01'],
	archive: ['M3.5 4.5h17v4h-17z', 'M5 8.5V19.5h14V8.5', 'M12 11.5v5', 'M9.5 14l2.5 2.5 2.5-2.5'],
	bell: ['M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15z', 'M10 20.5a2 2 0 0 0 4 0'],
	settings: [
		'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z',
		'M19.4 13.5a7.6 7.6 0 0 0 0-3l2-1.5-2-3.5-2.4 1a7.5 7.5 0 0 0-2.6-1.5L14 2.5h-4l-.4 2.5A7.5 7.5 0 0 0 7 6.5l-2.4-1-2 3.5 2 1.5a7.6 7.6 0 0 0 0 3l-2 1.5 2 3.5 2.4-1a7.5 7.5 0 0 0 2.6 1.5l.4 2.5h4l.4-2.5a7.5 7.5 0 0 0 2.6-1.5l2.4 1 2-3.5z'
	],
	menu: ['M4 7h16', 'M4 12h16', 'M4 17h16'],
	eye: ['M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z', 'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z'],
	eyeOff: [
		'M2.5 12S6 5.5 12 5.5 21.5 12 21.5 12 18 18.5 12 18.5 2.5 12 2.5 12z',
		'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z',
		'M4 20 20 4'
	],
	close: ['M6 6l12 12', 'M18 6 6 18'],
	panel: ['M4 5h16v14H4z', 'M9.5 5v14'],
	user: ['M12 12a4 4 0 1 0 0-8 4 4 0 0 0 0 8z', 'M4.5 20a7.5 7.5 0 0 1 15 0'],
	logout: ['M14 4H5v16h9', 'M10 12h10', 'M16.5 8.5 20 12l-3.5 3.5'],
	tag: ['M4 4h8l8 8-8 8-8-8z', 'M8 8h.01'],
	monitor: ['M3 5h18v11H3z', 'M9 20h6', 'M12 16v4'],
	sun: [
		'M12 16a4 4 0 1 0 0-8 4 4 0 0 0 0 8z',
		'M12 2.5v2M12 19.5v2M2.5 12h2M19.5 12h2M5.3 5.3l1.4 1.4M17.3 17.3l1.4 1.4M5.3 18.7l1.4-1.4M17.3 6.7l1.4-1.4'
	],
	moon: ['M20 14.5A8.5 8.5 0 0 1 9.5 4 8.5 8.5 0 1 0 20 14.5z']
} as const satisfies Record<string, readonly string[]>;

export type IconName = keyof typeof ICONS;
