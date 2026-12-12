# kexec-tools mapping the kernel and initrd rather than reading them into
# buffers of its own, so that a load holds the payload once (the kernel's
# copy), not twice. The second copy cannot be reclaimed: with an aarch64
# kernel (an uncompressed 70 MB) and an initrd it leaves a 512 MiB machine at
# the edge where arm64 loads fail at random, as they allocate the relocation
# page tables without retrying (__GFP_NORETRY) and pass over free pages the
# new kernel will occupy. Mapped, the files are page cache, which the kernel
# reclaims as needed.
kexec-tools:
kexec-tools.overrideAttrs (old: {
  postPatch = (old.postPatch or "") + ''
    substituteInPlace kexec/kexec.c \
      --replace-fail "return slurp_file(filename, r_size);" "return slurp_file_mmap(filename, r_size);"
    substituteInPlace kexec/arch/arm64/kexec-arm64.c \
      --replace-fail "slurp_file(arm64_opts.initrd," "slurp_file_mmap(arm64_opts.initrd,"
  '';
})
