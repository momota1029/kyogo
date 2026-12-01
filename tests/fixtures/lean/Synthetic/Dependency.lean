import Lean

/-! A dependency whose value can change while its type stays fixed. -/

open Lean Parser Command

/-- A source-level spelling of a theorem declaration for this synthetic package. -/
syntax (name := syntheticLemma) declModifiers "lemma " declId declSig declVal : command

macro_rules
  | `($mods:declModifiers lemma $id:declId $sig:declSig $value:declVal) =>
    `($mods:declModifiers theorem $id:declId $sig:declSig $value:declVal)

namespace Synthetic

/-- A value used through a second definition. -/
def seed : Nat := 2

/-- The value used by the tracked statements. -/
def bound : Nat := seed

end Synthetic
