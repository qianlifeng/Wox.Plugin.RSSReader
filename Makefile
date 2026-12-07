WASM_TARGET = wasm32-wasip1
WASM_OUT = target/$(WASM_TARGET)/release/wox_plugin_rss_reader.wasm
DIST_DIR = dist
PACKAGE = wox.plugin.rssreader.wox

.PHONY: test build package clean

test:
	cargo test

build:
	cargo build --target $(WASM_TARGET) --release
	rm -rf $(DIST_DIR)
	mkdir -p $(DIST_DIR)/images
	cp $(WASM_OUT) $(DIST_DIR)/wox_plugin_rss_reader.wasm
	cp plugin.json $(DIST_DIR)/plugin.json
	cp images/app.png $(DIST_DIR)/images/app.png

package: build
	rm -f $(PACKAGE)
	cd $(DIST_DIR) && zip -r ../$(PACKAGE) .
	rm -rf $(DIST_DIR)

clean:
	rm -rf $(DIST_DIR) target $(PACKAGE)
