"""Compiles a package's templates into a module of its crate."""

_COMPILER = Label("//kera-template/compiler:kera_template_compiler")

def template_sources(name, templates, module = "templates", srcs = None):
    """Copies the package's src/ to NAME/, and writes NAME/MODULE.rs, compiled from `templates`, beside it.

    Rattle looks for a module's file beside the crate's root, so the crate's root has to be the copy:

        template_sources(name = "app_src", templates = glob(["templates/*.html"]))
        rattle_binary(name = "app", root = "app_src/main.rs", srcs = [":app_src"], deps = ["//kera-template:kera_template", ...])

    and `mod templates;` in src/main.rs. The compiler's errors then name the copy under bazel-bin, whose path
    after NAME/ is the same as after src/.
    """
    if srcs == None:
        srcs = native.glob(["src/**"])
    if not templates:
        fail("%s has no templates" % name)

    outs = []
    commands = []
    for src in srcs:
        if not src.startswith("src/"):
            fail("%s copies only files under src/, not %s" % (name, src))
        out = name + "/" + src.removeprefix("src/")
        outs.append(out)
        commands.append("cp $(execpath %s) $(execpath %s)" % (src, out))

    generated = name + "/" + module + ".rs"
    if generated in outs:
        fail("src/%s.rs exists, so give the templates' module another name with `module`" % module)
    commands.append("$(execpath %s) $(execpath %s) %s" % (
        str(_COMPILER),
        generated,
        " ".join(["$(execpath %s)" % template for template in templates]),
    ))

    # The compiler is a source, not a tool, so it is built in the target's configuration: Rattle builds only for
    # x86-64 Linux, where the build runs too, and a tool's own configuration would prove the standard library again.
    native.genrule(
        name = name,
        srcs = srcs + templates + [_COMPILER],
        outs = outs + [generated],
        cmd = " && ".join(commands),
        message = "Compiling the templates of %s" % name,
    )
