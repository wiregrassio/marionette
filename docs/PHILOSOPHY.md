# Philosophy

This is the project's constitution. Every architectural choice traces to one of the laws below.
A design that contradicts a law is a bug in the design, not an argument to relax the law.

The context that produced these rules: Marionette is the only way a remote caller touches a
target. The caller is a model. It cannot see the container, the files, or the processes; it
sees only what tool calls return, and it acts on that. So a result that looks like success and
is not, a process that keeps working after the caller stopped watching, or an opening nobody
meant to leave, each turn directly into damage to a real repository or a real device. Each is
the easy default for a tool server. These laws exist to make all three impossible.

<brain-and-hands>

## 1. The caller is the brain, the container is the hands

**Judgment stays with the caller. The container executes exactly what it was told and decides
nothing.**

No model runs inside the container and it holds no API key. It does not plan, retry, summarize,
or interpret. A tool does one thing and reports what happened, and the caller composes tools
into work. When a proposed feature would need the container to understand what the caller is
trying to achieve, it belongs in the caller.

This is why the surface is small. A tool that edits a string does not need to know why. A tool
that runs a program does not need to know what the program is for. Machinery that knows nothing
about intent cannot make a decision above its authority, and its behavior can be enumerated and
tested.

</brain-and-hands>

<no-port>

## 2. The only way in is to start a process

**There is no listening socket. Reaching Marionette means holding the authority to run a
process in its container.**

Every opening needs an answer to who may use it and who can reach it. A network listener
answers with machinery: credentials, bind addresses, encryption. Each piece can be configured
wrong, and a listener with one of them wrong is open to anyone who can reach it. A stdio session has
no such pieces. The gate is the one that already guards the container: the Docker socket
locally, an SSH login remotely.

The law is stated as an absence so it can be checked as one: the source contains no listener,
and the image exposes no port. A future transport is a new decision against this law, with the
law changed first.

</no-port>

<one-vocabulary>

## 3. One vocabulary, defined once

**The tools are a small closed set of single verbs. Each is defined in exactly one place, and
everything else about it is derived.**

A tool's name, its parameters, their types and bounds, and its description live in one table.
The schema a caller is shown and the validation a call passes through are both computed from
that table. Limits come from validated configuration and reach the schema from there. Nothing
is written twice, so nothing can drift apart.

Capability grows by composition, not by adding verbs. `run` executes any program, so git, a
shell, a throughput test, and a log query are compositions the caller makes, not tools
Marionette grows. A new tool has to be something the existing nine cannot express.

</one-vocabulary>

<the-view-never-lies>

## 4. The view never lies

**What a tool returns is exact, bounded, and unambiguous about its own completeness. A failure
never looks like a result.**

The caller acts on what it is shown. So:

- A failure travels in the error channel, with a stable slug, every time. No tool returns an
  apology as content.
- A view that was cut says so and says how to get the rest. A count is a true count. A byte is
  a byte.
- A reading that has gone stale is reported as stale, not shown as current.
- A request that was malformed is the caller's error, answered as one. A broken internal
  invariant ends the process: there is no state in which the server keeps answering after it
  stopped being sure it is right.

The one place this takes judgment is `run`. A program that exits non-zero was run and
reported; that is a faithful result. A program that never ran, or was killed, is an error.

</the-view-never-lies>

<nothing-left-behind>

## 5. Every call is bounded and leaves nothing behind

**A tool call ends, and when it ends nothing it started is still running.**

Every `run` carries a deadline the caller chose, under a ceiling the operator set. Every result
is capped. Every child lives in a process group that dies with its call, whether the call
ended by exit, deadline, cancellation, or the caller hanging up. A process that escapes its
group is hunted by init. Work never continues for a caller that is no longer there to see it.

The cost is deliberate: a caller cannot leave a daemon running between calls. Forward motion
means the next call starts from a field with nothing unexpected moving in it.

</nothing-left-behind>

<facts-not-flags>

## 6. State is computed from facts, and a restart is a cold start

**Nothing is trusted because a file says so. Marionette keeps no state of its own that a
restart would need.**

Readiness is not a flag that could be left behind. It is a claim (this pid, started at this
tick) that a session checks against the kernel. Whether the target is mounted, who owns it,
whether a clone finished: each is read when it matters, from the place that cannot be stale.

Everything under the run directory is rebuilt at start. The target is the single durable thing,
and it is the operator's data, not Marionette's state: init will refuse a volume it does not
recognize, and it will never delete one.

Failure is pushed to the earliest moment. Every configuration key is required and validated
before anything is served. A container that cannot do its job does not start.

</facts-not-flags>

<the-container-is-the-boundary>

## 7. The container is the boundary

**What Marionette can do is exactly what its container was launched with. It adds no privilege,
hides none, and pretends to no boundary it does not enforce.**

The user, the mounts, the namespaces, and the capabilities are chosen by whoever starts the
container. `inspect` reports them. A program that is denied something says so through its own
exit status and output, passed on unaltered.

The file tools keep paths inside the target, and that is a guard against mistakes, said plainly.
It is not a sandbox, because `run` executes arbitrary programs. A boundary that is claimed and
not enforced is worse than none, since the caller plans around it.

</the-container-is-the-boundary>

<real-processes>

## 8. A guarantee not exercised against a real process is not a guarantee

**Behavior that crosses a process, a signal, or a mount is tested across that boundary. The
tests gate the build.**

Unit tests cover what is pure: parsing, path resolution, the registry, the glob matcher.
Process-level tests start the real binary with a real mount and drive it over real pipes,
because that is where the promises of laws 4, 5, and 6 are kept or broken: a timeout that
really kills a grandchild, a session that really refuses a dead init, a write that really
survives. The images cannot be built unless every test passes, so the gate is a fact of the
build and not a habit of the contributor.

The author of a change does not write the tests that judge it. Tests are written from the
contract, by someone who was not looking at the implementation.

</real-processes>

---

<how-the-laws-relate>

## How the laws relate

The brain and hands split (1) is what makes a small closed vocabulary (3) sufficient: hands
need verbs, not goals. A closed vocabulary is what makes an honest view (4) achievable, because
every result shape can be enumerated and every failure given a name. An honest view is only
worth having if the world it describes holds still, which is what bounded calls that leave
nothing behind (5) provide. Leaving nothing behind extends across restarts as facts over flags
(6): there is no remembered state to be wrong about. No port (2) and the container as the
boundary (7) are the same idea at two scales: authority is whatever the operator granted when
they started the thing, with nothing added by Marionette and nothing implied. And testing
against real processes (8) is what turns each of these from an intention into something the
build refuses to ship without.

Weaken one and the others cost more. A second definition of a tool makes the view unreliable.
A process left running makes every later view stale. A listener makes the boundary something
Marionette has to defend instead of something it inherits.

</how-the-laws-relate>
