# Be sure to restart your server when you modify this file.

# Version of your assets, change this if you want to expire all your assets.
Rails.application.config.assets.version = "1.0"

# frontend/javascript takes app/javascript's place in the load path, before vendor/javascript
# (bin/build-assets' LOAD_PATH).
paths = Rails.application.config.assets.paths
paths.insert(paths.index(Rails.root.join("vendor/javascript")) || paths.size, Rails.root.join("frontend/javascript"))
