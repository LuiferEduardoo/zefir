// Short-lived confirmations ("Service restarted").

export interface Toast {
	id: number;
	text: string;
	tone: 'success' | 'danger' | 'info';
}

class Toasts {
	items = $state<Toast[]>([]);
	#next = 1;

	push(text: string, tone: Toast['tone'] = 'success', ms = 4000): void {
		const id = this.#next++;
		this.items = [...this.items, { id, text, tone }];
		setTimeout(() => this.dismiss(id), ms);
	}

	dismiss(id: number): void {
		this.items = this.items.filter((t) => t.id !== id);
	}
}

export const toasts = new Toasts();
