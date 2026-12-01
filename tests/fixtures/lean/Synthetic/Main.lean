import Synthetic.Dependency

/-! Explicit declarations for the observation tests. -/

namespace Synthetic

universe u

/-- Reflexivity with implicit and instance arguments. -/
theorem «同じ» {α : Type u} [Inhabited α] (x : α) : x = x := rfl

/-- The bound equals itself. -/
lemma bound_eq : bound = bound := rfl

/-- The current bound. -/
def value : Nat := bound

/-- A definition with an inferred type. -/
def inferred := bound

/-- An abbreviation outside the observation profile. -/
abbrev ignored : Nat := bound

/-- A deliberately unfinished proof. -/
theorem unfinished : True := by sorry

/-- A proof depending on the unfinished declaration. -/
theorem inherited : True := unfinished

end Synthetic
