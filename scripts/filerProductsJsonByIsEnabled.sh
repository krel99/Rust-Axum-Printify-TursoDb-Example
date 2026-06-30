jq '.data |= map(.variants |= map(select(.is_enabled)))' products.json > products_enabled.json
