; Written for this project (the tree-sitter-dockerfile-updated crate doesn't export a highlight query).
[
  "ADD" "ARG" "AS" "CMD" "COPY" "CROSS_BUILD" "ENTRYPOINT" "ENV" "EXPOSE" "FROM" "HEALTHCHECK"
  "LABEL" "MAINTAINER" "ONBUILD" "RUN" "SHELL" "STOPSIGNAL" "USER" "VOLUME" "WORKDIR"
] @keyword
(image_name) @type
[(image_tag) (image_digest)] @number
(image_alias) @label
[(double_quoted_string) (single_quoted_string) (json_string)] @string
(expansion) @variable
(env_pair) @property
(param) @attribute
(expose_port) @number
(escape_sequence) @escape
(comment) @comment
