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
	bell: ['M6 16V11a6 6 0 0 1 12 0v5l1.5 2h-15z', 'M10 20.5a2 2 0 0 0 4 0'],
	settings: [
		'M12 15a3 3 0 1 0 0-6 3 3 0 0 0 0 6z',
		'M19.4 13.5a7.6 7.6 0 0 0 0-3l2-1.5-2-3.5-2.4 1a7.5 7.5 0 0 0-2.6-1.5L14 2.5h-4l-.4 2.5A7.5 7.5 0 0 0 7 6.5l-2.4-1-2 3.5 2 1.5a7.6 7.6 0 0 0 0 3l-2 1.5 2 3.5 2.4-1a7.5 7.5 0 0 0 2.6 1.5l.4 2.5h4l.4-2.5a7.5 7.5 0 0 0 2.6-1.5l2.4 1 2-3.5z'
	],
	menu: ['M4 7h16', 'M4 12h16', 'M4 17h16'],
	close: ['M6 6l12 12', 'M18 6 6 18']
} as const satisfies Record<string, readonly string[]>;

export type IconName = keyof typeof ICONS;
