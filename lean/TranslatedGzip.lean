import TranslatedStep
import TranslatedInflateZlib

/-!
# gzip members, as `wado lean` translates them, are the spec's `gzipAt`
-/

open Wado Translated Zlib TranslatedInflateZlib TranslatedStep

namespace TranslatedGzip

theorem starts_eq {input : Bytes} {data : ByteArray} (hr : Rep input data) (i : Nat) (hi : i + 2 < 2 ^ 31) :
    «core:zlib/starts_gzip_member» (sliceOf input) (Int32.ofNat i) = pure (startsGzipMember data i) := by
  have := hr.hsz
  have := hr.h30
  by_cases h : i + 1 < data.size
  · wado_step [«core:zlib/starts_gzip_member», sliceOf, hr.hu, hr.hd, Nat.zero_add, startsGzipMember, h,
      TranslatedInflateBits.get!_eq]
  · wado_step [«core:zlib/starts_gzip_member», sliceOf, hr.hu, startsGzipMember, h]

end TranslatedGzip
