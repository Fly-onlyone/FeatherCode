; One entry for each request: its name, or its method and address.
(section
  name_tag: (comment
    name: (request_name) @name)
  request: (request)) @item

(section
  !name_tag
  separator: (request_separator
    name: (request_name) @name)
  request: (request)) @item

(section
  !name_tag
  separator: (request_separator
    !name)
  request: (request
    method: (method)? @context
    url: (target_url) @name)) @item

(section
  !name_tag
  !separator
  request: (request
    method: (method)? @context
    url: (target_url) @name)) @item
