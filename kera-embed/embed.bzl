"""Builds a package's files into a crate, in place of include_bytes!, which Rattle doesn't have."""

load("@rattle//bazel:rules.bzl", "rattle_library")

_TOOL = Label("//kera-embed/tool:kera_embed_tool")
_RUNTIME = Label("//kera-embed:kera_embed")
_STD = Label("@rattle//library/std")

_PATH_CHARACTERS = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-._~/"
_NAME_CHARACTERS = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_"

def _check_path(name, src, path):
    if not path:
        fail("%s: %s is the whole of strip_prefix, so it has no path" % (name, src))
    for character in path.elems():
        if character not in _PATH_CHARACTERS:
            fail("%s: %s has %r, and a path has only letters, digits and - . _ ~ /" % (name, src, character))
    for segment in path.split("/"):
        if segment in ["", ".", ".."]:
            fail("%s: %s has an empty, . or .. segment" % (name, src))

def embedded_files(name, srcs, strip_prefix = "", gzip = False, **kwargs):
    """A crate NAME whose `files()` returns a `kera_embed::Files` over `srcs`, each with its SHA-256.

    `srcs` are files of the calling package, usually a glob, and each is found by its path in the package with
    `strip_prefix` taken off:

        embedded_files(name = "app_static", srcs = glob(["static/**"]), strip_prefix = "static/")
        rattle_binary(name = "app", deps = [":app_static", "@keratine//kera-embed:kera_embed", ...])

    and `app_static::files().find("style.css")` in the code. A path has only letters, digits and - . _ ~ /, so that a
    request names it as it is. With `gzip = True`, each file that shrinks also gets a gzip copy, made by `kera-gzip`
    at build time, for a server to send to a client that takes gzip. Other arguments, such as `visibility`, go to the
    crate's `rattle_library`.

    A file of over 65,536 bytes stops the build, since Rattle has no proof of so long a byte string. With
    `proved = False` it doesn't, but then nothing above the crate can be proved either.
    """
    if not srcs:
        fail("%s has no files" % name)
    for character in name.elems():
        if character not in _NAME_CHARACTERS:
            fail("%s is a crate's name, so it has only letters, digits and _" % name)

    pairs = []
    for src in srcs:
        if src.startswith(":") or src.startswith("//") or src.startswith("@"):
            fail("%s embeds files of its own package, by their paths in it, not %s" % (name, src))
        if not src.startswith(strip_prefix):
            fail("%s: %s doesn't start with strip_prefix %s" % (name, src, strip_prefix))
        path = src.removeprefix(strip_prefix)
        _check_path(name, src, path)
        pairs.append("%s=$(execpath %s)" % (path, src))

    flags = "--gzip " if gzip else ""

    # Only a plain False lifts the limit on a file's size: what a select() gives isn't known here.
    if kwargs.get("proved", True) == False:
        flags += "--unproved "

    root = name + "/lib.rs"

    # The tool is a source, not a tool, so it is built in the target's configuration: Rattle builds only for x86-64
    # Linux, where the build runs too, and a tool's own configuration would prove the standard library again.
    native.genrule(
        name = name + "_root",
        srcs = srcs + [_TOOL],
        outs = [root],
        cmd = "$(execpath %s) %s$@ %s" % (str(_TOOL), flags, " ".join(pairs)),
        message = "Embedding the files of %s" % name,
    )

    # A package's specs/ and proofs/ are its own crate's, not this one's.
    rattle_library(
        name = name,
        srcs = [":" + name + "_root"],
        root = root,
        specs = [],
        proofs = [],
        deps = [_RUNTIME, _STD],
        **kwargs
    )
