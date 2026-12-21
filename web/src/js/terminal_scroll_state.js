export class TerminalScrollState {
    constructor({ sessionId, onChange } = {}) {
        this.sessionId = sessionId;
        this.onChange = onChange || (() => {});
        this.autoFollow = true;
        this.programmaticScroll = false;
        this.needsReconcile = false;
    }

    isAtBottom(term) {
        const active = term && term.buffer && term.buffer.active;
        if (!active) return false;
        return active.viewportY >= active.baseY;
    }

    shouldFollow(term) {
        return this.autoFollow || this.isAtBottom(term);
    }

    setAutoFollow(next) {
        if (this.autoFollow === next) return;
        this.autoFollow = next;
        this.onChange(this);
    }

    handleXtermScroll(term) {
        if (this.programmaticScroll) {
            this.needsReconcile = true;
            return;
        }
        this.setAutoFollow(this.isAtBottom(term));
    }

    isViewportAtBottom(viewport) {
        if (!viewport) return false;
        const maxScrollTop = Math.max(0, (viewport.scrollHeight || 0) - (viewport.clientHeight || 0));
        return viewport.scrollTop >= maxScrollTop - 1;
    }

    handleViewportScroll(viewport, term) {
        if (this.programmaticScroll) {
            this.needsReconcile = true;
            return;
        }
        if (viewport) {
            this.setAutoFollow(this.isViewportAtBottom(viewport));
            return;
        }
        this.setAutoFollow(this.isAtBottom(term));
    }

    withProgrammaticScroll(fn) {
        this.programmaticScroll = true;
        try {
            return fn();
        } finally {
            this.programmaticScroll = false;
        }
    }

    reconcileAfterProgrammaticScroll(term) {
        if (!this.needsReconcile) return;
        this.needsReconcile = false;
        this.setAutoFollow(this.isAtBottom(term));
    }

    scrollToBottom(term) {
        this.setAutoFollow(true);
        this.withProgrammaticScroll(() => {
            if (term && term.scrollToBottom) term.scrollToBottom();
        });
        this.reconcileAfterProgrammaticScroll(term);
    }

    scrollToTop(term) {
        this.setAutoFollow(false);
        if (term && term.scrollToTop) term.scrollToTop();
    }

    scrollPages(term, pages) {
        if (pages < 0) this.setAutoFollow(false);
        if (term && term.scrollPages) term.scrollPages(pages);
        if (pages > 0 && this.isAtBottom(term)) this.setAutoFollow(true);
    }

    scrollLines(term, lines) {
        if (lines < 0) this.setAutoFollow(false);
        if (term && term.scrollLines) term.scrollLines(lines);
        if (lines > 0 && this.isAtBottom(term)) this.setAutoFollow(true);
    }
}
