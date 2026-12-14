export PATH := $(PATH):/opt/cargo/bin
.PHONY: all clean
all:
	cargo build --release
	cp target/release/libbash_injection.so .

clean:
	cargo clean
	rm -f libbash_injection.so
