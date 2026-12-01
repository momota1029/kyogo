import Lean

/-! # Kyogo Lean observation helper

The Rust caller supplies verified source bytes and a search path for an isolated Lake build.
Lean's frontend elaborates the source and this helper exports an experimental JSON DTO.
-/

open Lean Elab

namespace KyogoObserve

private def tagged (kind : String) (fields : List (String × Json) := []) : Json :=
  Json.mkObj (("kind", toJson kind) :: fields)

private def nameJson (name : Name) : Json :=
  toJson (go name [])
where
  go : Name → List Json → List Json
    | .anonymous, acc => acc
    | .str p s, acc => go p (tagged "string" [("value", toJson s)] :: acc)
    | .num p n, acc => go p (tagged "number" [("value", toJson (toString n))] :: acc)

private def parseName (json : Json) : Except String Name := do
  let parts ← json.getArr?
  parts.foldlM (init := .anonymous) fun name part => do
    let kind ← part.getObjValAs? String "kind"
    let value ← part.getObjValAs? String "value"
    match kind with
    | "string" => return .str name value
    | "number" =>
      let some n := value.toNat? | throw "invalid numeric name component"
      return .num name n
    | _ => throw "unknown name component"

private def binderInfoJson : BinderInfo → Json
  | .default => toJson "explicit"
  | .implicit => toJson "implicit"
  | .strictImplicit => toJson "strict_implicit"
  | .instImplicit => toJson "instance_implicit"

private partial def levelJson (params : List Name) : Level → Except String Json
  | .zero => return tagged "zero"
  | .succ l => return tagged "succ" [("of", ← levelJson params l)]
  | .max l r => return tagged "max" [("left", ← levelJson params l), ("right", ← levelJson params r)]
  | .imax l r => return tagged "imax" [("left", ← levelJson params l), ("right", ← levelJson params r)]
  | .param name => do
    let some i := params.idxOf? name | throw s!"unbound universe parameter {name}"
    return tagged "param" [("index", toJson i)]
  | .mvar _ => throw "unresolved universe metavariable"

private partial def exprJson (params : List Name) : Expr → Except String Json
  | .bvar i => return tagged "bvar" [("index", toJson i)]
  | .sort l => return tagged "sort" [("level", ← levelJson params l)]
  | .const name ls => do
    return tagged "const"
      [("name", nameJson name), ("levels", toJson (← ls.mapM (levelJson params)))]
  | .app f a => do
    return tagged "app"
      [("function", ← exprJson params f), ("argument", ← exprJson params a)]
  | .lam name d b info => do
    return tagged "lambda"
      [("binder", nameJson name), ("info", binderInfoJson info),
       ("domain", ← exprJson params d), ("body", ← exprJson params b)]
  | .forallE name d b info => do
    return tagged "forall"
      [("binder", nameJson name), ("info", binderInfoJson info),
       ("domain", ← exprJson params d), ("body", ← exprJson params b)]
  | .letE name d v b nonDep => do
    return tagged "let"
      [("binder", nameJson name), ("domain", ← exprJson params d), ("value", ← exprJson params v),
       ("body", ← exprJson params b), ("non_dependent", toJson nonDep)]
  | .lit (.natVal n) => return tagged "nat" [("value", toJson (toString n))]
  | .lit (.strVal s) => return tagged "string" [("value", toJson s)]
  | .proj name i v => do
    return tagged "proj"
      [("structure", nameJson name), ("index", toJson i), ("value", ← exprJson params v)]
  | .mdata _ e => exprJson params e
  | .fvar _ => throw "unresolved free variable"
  | .mvar _ => throw "unresolved expression metavariable"

private abbrev ByteRange := Nat × Nat

private def syntaxRange (stx : Syntax) : Option ByteRange := do
  let beginPos ← stx.getPos? (canonicalOnly := true)
  let endPos ← stx.getTailPos? (canonicalOnly := true)
  return (beginPos.byteIdx, endPos.byteIdx)

private def rangeJson (range : ByteRange) : Json :=
  toJson #[range.1, range.2]

private structure Explicit where
  kind : String
  command : ByteRange
  name : ByteRange
  signature : ByteRange
  body : ByteRange

-- Match the elaborator's selection against the original parsed identifier.
-- Generated helpers can have a parent's range, so both the name and the syntax must agree.
private def explicitCommand
    (wanted : Name) (selection : ByteRange) (command : Syntax) : Option Explicit := do
  let decl := if command.isOfKind `Lean.Parser.Command.declaration then command[1] else command
  let args := decl.getArgs
  let offset ← if decl.isOfKind `Lean.Parser.Command.theorem ||
      decl.isOfKind `Lean.Parser.Command.definition then some 0
    else if args.size == 5 && args[1]!.isAtom && args[1]!.getAtomVal == "lemma" then some 1
    else none
  let keyword := args[offset]!.getAtomVal
  let ident := args[offset + 1]![0]
  guard ident.isIdent
  let parsed := ident.getId.eraseMacroScopes
  guard (parsed.isSuffixOf wanted || parsed == (`_root_ ++ wanted))
  let name ← syntaxRange ident
  guard (selection == name)
  let commandRange ← syntaxRange command
  let signature := (syntaxRange args[offset + 2]!).getD (name.2, name.2)
  let body ← syntaxRange args[offset + 3]!
  return { kind := keyword, command := commandRange, name, signature, body }

private def raise : Except String α → IO α
  | .ok value => pure value
  | .error message => throw (IO.userError message)

private def checkMessages (messages : MessageLog) : IO Unit := do
  if messages.hasErrors then
    let rendered ← messages.toList.mapM (fun message => liftM (m := BaseIO) message.toString)
    throw <| IO.userError (String.join rendered)

private def owner (env : Environment) (name : Name) : Name :=
  match env.getModuleIdxFor? name with
  | some index => env.header.moduleNames[index.toNat]!
  | none => env.mainModule

private def refJson (env : Environment) (name : Name) : Json :=
  Json.mkObj [("module", nameJson (owner env name)), ("name", nameJson name)]

private def refsJson (env : Environment) (expr : Expr) : Json :=
  toJson (expr.getUsedConstants.map (refJson env))

private def lookup (env : Environment) (name : Name) : IO ConstantInfo := do
  let some c := env.find? name | throw <| IO.userError s!"missing dependency {name}"
  return c

/-- Collect original identifier occurrences and their elaborated targets, including
locals as unresolved markers. A reused range can have more than one elaboration. -/
private partial def identifierTargets
    (tree : InfoTree) (out : Array (ByteRange × Option Name)) :
    Array (ByteRange × Option Name) :=
  match tree with
  | .context _ child => identifierTargets child out
  | .hole _ => out
  | .node info children =>
    let out := match info with
      | .ofTermInfo term =>
        match term.stx with
        | .ident (.original ..) .. =>
          match syntaxRange term.stx with
          | some range => out.push (range, term.expr.getAppFn.constName?)
          | none => out
        | _ => out
      | _ => out
    children.foldl (fun acc child => identifierTargets child acc) out

private def exportDecl
    (ctx : Core.Context) (original : FileMap) (env : Environment)
    (commands : Array Syntax) (identifiers : Array (ByteRange × Option Name)) (name : Name) :
    IO (Option (Json × Array Name)) := do
  if env.isImportedConst name || isPrivateName name then
    return none
  let some c := env.find? name | return none
  let some ranges ← (findDeclarationRangesCore? name : CoreM _).toIO' ctx { env }
    | return none
  let toByte (pos : Position) := (ctx.fileMap.ofPosition pos).byteIdx
  let selection := (toByte ranges.selectionRange.pos, toByte ranges.selectionRange.endPos)
  let #[decl] := commands.filterMap (explicitCommand name selection) | return none
  match decl.kind, c with
  | "def", .defnInfo _ | "theorem", .thmInfo _ | "lemma", .thmInfo _ => pure ()
  | _, _ => return none
  let some value := c.value? (allowOpaque := true) | return none

  -- Axioms traverse proof dependencies, including those in imported declarations.
  let axioms ← (collectAxioms name : CoreM _).toIO' ctx { env }
  let ty ← raise (exprJson c.levelParams c.type)
  let val ← raise (exprJson c.levelParams value)
  -- The parser normalizes CRLF. Convert through character positions to original bytes.
  let originalByte (offset : Nat) :=
    (original.ofPosition (ctx.fileMap.toPosition ⟨offset⟩)).byteIdx
  let originalRange (range : ByteRange) :=
    rangeJson (originalByte range.1, originalByte range.2)
  -- Retain every target at a source range so the Rust adapter can reject ambiguity.
  let identifiers := identifiers.filterMap fun (range, target) =>
    if decl.name.2 ≤ range.1 && range.2 ≤ decl.command.2 then
      some (Json.mkObj [("bytes", originalRange range), ("target", toJson (target.map nameJson))])
    else none
  let result := Json.mkObj [
    ("name", nameJson name), ("kind", toJson decl.kind), ("identifiers", toJson identifiers),
    ("command", originalRange decl.command), ("name_span", originalRange decl.name),
    ("signature", originalRange decl.signature), ("body", originalRange decl.body),
    ("universe_parameters", toJson (c.levelParams.map nameJson)),
    ("type", ty), ("value", val),
    ("type_dependencies", refsJson env c.type), ("value_dependencies", refsJson env value),
    ("axioms", toJson (axioms.map nameJson)), ("has_sorry", toJson (axioms.contains `sorryAx))]
  return some (result, c.type.getUsedConstants ++ value.getUsedConstants)

private def closure (env : Environment) (initial : Array Name) : IO (Array Json) := do
  let mut pending := initial
  let mut seen : NameSet := {}
  let mut rows := #[]
  -- Walk local definition bodies and all local dependency types. Imported toolchain
  -- declarations form the boundary, and theorem proofs are separate from statements.
  while let some name := pending.back? do
    pending := pending.pop
    if seen.contains name || (owner env name).getRoot != env.mainModule.getRoot then
      continue
    seen := seen.insert name
    let c ← lookup env name
    let definition := match c with
      | .defnInfo d => some d.value
      | .opaqueInfo d => some d.value
      | _ => none
    pending := pending ++ c.type.getUsedConstants
    if let some value := definition then
      pending := pending ++ value.getUsedConstants
    rows := rows.push (Json.mkObj [
      ("reference", refJson env name), ("universe_count", toJson c.levelParams.length),
      ("type", ← raise (exprJson c.levelParams c.type)),
      ("definition", toJson (← raise (definition.mapM (exprJson c.levelParams)))),
      ("type_dependencies", refsJson env c.type),
      ("definition_dependencies", definition.map (refsJson env) |>.getD (toJson (#[] : Array Json)))])
  return rows

/-- Elaborates one ordinary module and exports the specified explicit declarations. -/
unsafe def run (args : List String) : IO Unit := do
  let [file, input, output, display] := args | throw <| IO.userError "invalid helper arguments"
  let request ← raise (Json.parse (← IO.FS.readFile input))
  let moduleName ← raise (parseName (← raise (request.getObjVal? "module")))
  let names ← raise ((← raise (request.getObjValAs? (Array Json) "names")).mapM parseName)
  let src ← IO.FS.readFile file
  let ctx := Parser.mkInputContext src display

  -- Reuse the frontend's header and command processing so ranges can be matched
  -- against the original command syntax, even when a lemma macro expands to a theorem.
  Lean.enableInitializersExecution
  let (header, parserState, messages) ← Parser.parseHeader ctx
  checkMessages messages
  if HeaderSyntax.isModule header then
    throw <| IO.userError "module-system source is outside the Lean observation profile"
  let opts := Elab.async.set {} false
  let (env, messages) ← processHeader header opts messages ctx (mainModule := moduleName)
  checkMessages messages
  let state ← IO.processCommands ctx parserState (Command.mkState env messages opts)
  checkMessages state.commandState.messages
  let env := state.commandState.env
  let core := { fileName := display, fileMap := ctx.fileMap : Core.Context }
  let original := FileMap.ofString src
  let identifiers := state.commandState.infoState.trees.foldl
    (fun out tree => identifierTargets tree out) #[]
  let mut decls := #[]
  let mut deps := #[]
  for name in names do
    let some (row, refs) ← exportDecl core original env state.commands identifiers name
      | IO.FS.writeFile output (Json.mkObj [("unknown", nameJson name)]).compress
        return
    decls := decls.push row
    deps := deps ++ refs
  let result := Json.mkObj [
    ("declarations", toJson decls), ("dependencies", toJson (← closure env deps)),
    ("imports", toJson (env.header.moduleNames.map nameJson))]
  IO.FS.writeFile output result.compress

end KyogoObserve

/-- Entry point for the toolchain-specific subprocess. -/
unsafe def main (args : List String) : IO Unit :=
  KyogoObserve.run args
