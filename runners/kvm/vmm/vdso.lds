/* Derived from Fenders' runtime/native/vdso.lds (Apache-2.0; see NOTICE). */
LINUX_2.6 { global: __vdso_clock_gettime; clock_gettime; local: *; };
