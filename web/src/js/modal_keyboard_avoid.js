    _installModalKeyboardAvoidance() {
        if (this._syncFormViewport) return;
        const viewport = window.visualViewport;
        const surfaces = '#loginView, #unlockView, .modal-overlay, .omt-modal-overlay';
        let current;
        let pending;
        const update = () => {
            pending = false;
            const field = document.activeElement;
            const surface = field?.closest(surfaces);
            if (current && current !== surface) current.style.removeProperty('--omt-form-height');
            current = surface;
            if (!surface) return;

            // An edge-to-edge WebView may report the keyboard without resizing its viewport.
            const insets = this._lastAndroidInsets;
            const keyboardTop = innerHeight - (insets?.imeVisible ? Number(insets.imeBottom) || 0 : 0);
            const visibleBottom = viewport && viewport.scale === 1
                ? viewport.height + viewport.offsetTop : innerHeight;
            const bottom = Math.min(visibleBottom, keyboardTop);
            if (bottom > 0 && bottom < innerHeight) {
                surface.style.setProperty('--omt-form-height', Math.floor(bottom) + 'px');
            } else {
                surface.style.removeProperty('--omt-form-height');
            }
            if (field.matches('input, textarea, [contenteditable="true"]')) {
                const block = field.matches('.login-input, .tofu-code-input') ? 'center' : 'nearest';
                field.scrollIntoView({ block, inline: 'nearest' });
            }
        };
        this._syncFormViewport = () => {
            if (pending || (!current && !document.activeElement?.closest(surfaces))) return;
            pending = true;
            requestAnimationFrame(update);
        };
        document.addEventListener('focusin', this._syncFormViewport);
        document.addEventListener('focusout', this._syncFormViewport);
        (viewport || window).addEventListener('resize', this._syncFormViewport);
    }
